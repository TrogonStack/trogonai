"""Source projection controls for retained-history inspection."""
import copy
import os
from pathlib import Path
import unittest

from history import Inspector, inspect_projection, inspection_contracts, render_inspection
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
        path = os.environ.get("JOURNAL_INSPECT_LLBC", ".trogonai/analysis/journal-source-proof/inspect-final.llbc")
        self.crate = load(Path(path))

    def test_actual_source_guards_and_index_are_rendered(self):
        rendered = render_inspection(self.crate)
        for operation in ("def inspectWith", "findPosition", "sourceSequenceEqBy", "batch", "events"):
            self.assertIn(operation, rendered)
        self.assertTrue(inspect_projection(self.crate))

    def test_trusted_operations_are_reported(self):
        contracts = inspection_contracts(self.crate)
        for expected in ("core::slice::binary_search_by_key", "core::cmp::PartialOrd::lt",
                         "core::iter::traits::iterator::Iterator::eq",
                         "std::collections::hash::set::contains",
                         "trogon_decider_runtime::event::event_id::eq",
                         "trogon_decider_runtime::headers::header_map::eq"):
            self.assertIn(expected, contracts)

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

    def test_changed_field_type_is_rejected(self):
        changed = copy.deepcopy(self.crate)
        declaration = next(d for d in changed.decls if d and name(d).endswith("::Event"))
        fields = declaration["kind"]["Struct"]
        fields[0]["ty"] = copy.deepcopy(fields[1]["ty"])
        with self.assertRaisesRegex(ValueError, "Unsupported"):
            render_inspection(changed)

    def test_reordered_record_fields_follow_compiler_projections(self):
        baseline = render_inspection(self.crate)
        changed = copy.deepcopy(self.crate)
        projection = Inspector(changed)
        permutations = {}
        for identity, declaration in enumerate(changed.decls):
            if declaration and name(declaration).split("::")[-1] in {"AppendStreamRequest", "ReadStreamResponse"}:
                fields = declaration["kind"]["Struct"]
                permutations[identity] = {old: len(fields) - 1 - old for old in range(len(fields))}
                fields.reverse()

        def remap(value):
            if isinstance(value, dict):
                field = value.get("Projection")
                if field and isinstance(field[1], dict) and "Field" in field[1]:
                    base = projection._resolve_type(field[0]["ty"])
                    adt = base.get("Adt", {})
                    if adt.get("id") in permutations:
                        field[1]["Field"][1] = permutations[adt["id"]][field[1]["Field"][1]]
                for nested in value.values():
                    remap(nested)
            elif isinstance(value, list):
                for nested in value:
                    remap(nested)

        for function in changed.functions:
            if function and isinstance(function.get("body"), dict):
                remap(function["body"])
        self.assertEqual(render_inspection(changed), baseline)

    def test_event_equality_body_is_source_bound(self):
        baseline = render_inspection(self.crate)
        for field in ("id", "typeName", "content", "headers"):
            self.assertIn("(left)." + field, baseline)
        changed = copy.deepcopy(self.crate)
        function = next(f for f in changed.functions if f and name(f) == "trogon_decider_runtime::event::eq")
        body = function["body"]["Structured"]["body"]
        false_assignment = next(s for s in statements(body) if isinstance(s["kind"], dict)
                                and "Assign" in s["kind"]
                                and s["kind"]["Assign"][0]["kind"] == {"Local": 0}
                                and "Use" in s["kind"]["Assign"][1])
        body["statements"] = [copy.deepcopy(false_assignment), {"kind": "Return"}]
        self.assertNotEqual(render_inspection(changed), baseline)

    def test_missing_source_event_equality_is_rejected(self):
        changed = copy.deepcopy(self.crate)
        function = next(f for f in changed.functions if f and name(f) == "trogon_decider_runtime::event::eq")
        function["item_meta"]["name"][-1] = {"Ident": ["missing_event_equality", 0]}
        with self.assertRaisesRegex(ValueError, "Unsupported missing or ambiguous inspector Event equality body"):
            render_inspection(changed)

    def test_binary_search_key_is_source_bound(self):
        baseline = render_inspection(self.crate)
        changed = copy.deepcopy(self.crate)
        body = list(statements(inspector(changed)["body"]["Structured"]["body"]))
        search = next(s["kind"]["Call"]["call"] for s in body
                      if isinstance(s["kind"], dict) and "Call" in s["kind"]
                      and name(changed.functions[s["kind"]["Call"]["call"]["func"]["Regular"]["kind"]["Fun"]])
                      == "core::slice::binary_search_by_key")
        key_local = search["args"][2]["Move"]["kind"]["Local"]
        closure = next(s["kind"]["Assign"][1]["Aggregate"][0]["Adt"][0]["id"] for s in body
                       if isinstance(s["kind"], dict) and "Assign" in s["kind"]
                       and s["kind"]["Assign"][0]["kind"] == {"Local": key_local}
                       and "Aggregate" in s["kind"]["Assign"][1])
        projection = Inspector(changed)
        replacements = 0
        for (identity, _), function in projection.closures.items():
            if identity != closure:
                continue
            for statement in statements(function["body"]["Structured"]["body"]):
                kind = statement["kind"]
                if not isinstance(kind, dict) or "Assign" not in kind:
                    continue
                expression = kind["Assign"][1]
                if "Use" not in expression:
                    continue
                operand = expression["Use"][0]
                for movement in ("Move", "Copy"):
                    place = operand.get(movement, {})
                    projection = place.get("kind", {}).get("Projection")
                    if projection and projection[1] == {"Field": [None, 2]}:
                        projection[1] = {"Field": [None, 0]}
                        replacements += 1
        self.assertGreater(replacements, 0)
        with self.assertRaisesRegex(ValueError, "Unsupported binary search key"):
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
