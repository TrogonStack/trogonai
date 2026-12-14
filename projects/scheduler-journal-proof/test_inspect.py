"""Source projection controls for retained-history inspection."""
import copy
import os
from pathlib import Path
import unittest

from history import inspect_projection, render_inspection
from source import load, name


INSPECT = "trogon_decider_runtime::stream::recover_append::inspect"


def inspector(crate):
    return next(function for function in crate.functions if function and name(function) == INSPECT)


def statements(block):
    for statement in block["statements"]:
        yield statement
        kind = statement["kind"]
        if isinstance(kind, dict) and "Switch" in kind:
            for branch in kind["Switch"]["branches"]:
                yield from statements(branch)


class InspectProjectionTests(unittest.TestCase):
    def setUp(self):
        path = os.environ.get("JOURNAL_INSPECT_LLBC", ".trogonai/analysis/journal-source-proof/inspect.llbc")
        self.crate = load(Path(path))

    def test_actual_source_guards_and_index_are_rendered(self):
        rendered = render_inspection(self.crate)
        for operation in ("def inspectWith", "findPosition", "sourceSequenceEqBy", "batch", "events"):
            self.assertIn(operation, rendered)
        self.assertTrue(inspect_projection(self.crate))

    def test_count_guard_mutation_changes_the_generated_program(self):
        baseline = render_inspection(self.crate)
        changed = copy.deepcopy(self.crate)
        replacements = 0
        for statement in statements(inspector(changed)["body"]["Structured"]["body"]):
            kind = statement["kind"]
            if isinstance(kind, dict) and "Assign" in kind:
                expression = kind["Assign"][1]
                if isinstance(expression, dict) and expression.get("BinaryOp", [None])[0] == "Ne":
                    expression["BinaryOp"][0] = "Eq"
                    replacements += 1
        self.assertGreater(replacements, 0)
        self.assertNotEqual(render_inspection(changed), baseline)

    def test_returned_index_mutation_changes_the_generated_program(self):
        baseline = render_inspection(self.crate)
        changed = copy.deepcopy(self.crate)
        zero = None
        body = inspector(changed)["body"]["Structured"]["body"]
        for statement in statements(body):
            kind = statement["kind"]
            if isinstance(kind, dict) and "Assign" in kind:
                expression = kind["Assign"][1]
                if isinstance(expression, dict) and expression.get("BinaryOp", [None])[0] == "Eq":
                    zero = expression["BinaryOp"][2]
                    break
        self.assertIsNotNone(zero)
        replacements = 0
        for statement in statements(body):
            kind = statement["kind"]
            if isinstance(kind, dict) and "Assign" in kind:
                expression = kind["Assign"][1]
                if isinstance(expression, dict) and isinstance(expression.get("BinaryOp", [None])[0], dict):
                    if "Sub" in expression["BinaryOp"][0]:
                        expression["BinaryOp"][2] = copy.deepcopy(zero)
                        replacements += 1
        self.assertGreater(replacements, 0)
        self.assertNotEqual(render_inspection(changed), baseline)

    def test_unknown_call_is_rejected(self):
        changed = copy.deepcopy(self.crate)
        function = next(function for function in changed.functions
                        if function and name(function) == "core::slice::is_empty")
        function["item_meta"]["name"][-1] = {"Ident": ["unmodeled_inspection_call", 0]}
        with self.assertRaisesRegex(ValueError, "Unsupported"):
            render_inspection(changed)

    def test_unknown_statement_is_rejected(self):
        changed = copy.deepcopy(self.crate)
        body = inspector(changed)["body"]["Structured"]["body"]
        body["statements"].insert(0, {"kind": {"UnknownOperation": None}})
        with self.assertRaisesRegex(ValueError, "Unsupported"):
            render_inspection(changed)

    def test_source_text_and_debug_local_names_do_not_define_semantics(self):
        baseline = render_inspection(self.crate)
        changed = copy.deepcopy(self.crate)
        for function in changed.functions:
            if function and name(function).startswith(INSPECT):
                function["item_meta"]["source_text"] = "not used by the projection"
                if isinstance(function.get("body"), dict) and "Structured" in function["body"]:
                    for local in function["body"]["Structured"]["locals"]["locals"]:
                        local["name"] = "renamed_debug_local"
        self.assertEqual(render_inspection(changed), baseline)


if __name__ == "__main__":
    unittest.main()
