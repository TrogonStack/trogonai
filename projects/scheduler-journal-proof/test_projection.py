"""Negative controls for the source projection, separate from Rust mutations."""
import copy
import os
from pathlib import Path
import unittest

from project import check_schema, codec_projection, validate_caller_accessors
from source import RECORD, load, name
from render import render_partial


class SchemaTests(unittest.TestCase):
    def setUp(self):
        self.crate = load(Path(os.environ["JOURNAL_RECORD_LLBC"]))

    def stored_event(self):
        return next(d for d in self.crate.decls if d and name(d) == RECORD + "::StoredEvent")

    def test_schema_is_derived_from_compiler_fields(self):
        schema = check_schema(self.crate)
        self.assertEqual(schema.get("StoredEvent"), ["id", "type", "content", "headers"])
        self.assertEqual(schema.get("StoredWakeup"),
                         ["version", "command_id", "schedule_id", "guard", "events", "confirmed"])

    def test_skipped_payload_is_rejected(self):
        field = next(f for f in self.stored_event()["kind"]["Struct"] if f["name"] == "content")
        field["attr_info"]["attributes"].append({"Unknown": {"path": "serde", "args": "skip"}})
        with self.assertRaisesRegex(ValueError, "attribute"):
            check_schema(self.crate)

    def test_payload_type_change_is_rejected(self):
        fields = self.stored_event()["kind"]["Struct"]
        content = next(field for field in fields if field["name"] == "content")
        content["ty"] = next(field["ty"] for field in fields if field["name"] == "type")
        with self.assertRaisesRegex(ValueError, "type"):
            check_schema(self.crate)

    def test_stored_guard_payload_type_change_is_rejected(self):
        guard = next(d for d in self.crate.decls if d and name(d) == RECORD + "::ExactGuard")
        fields = self.stored_event()["kind"]["Struct"]
        guard["kind"]["Enum"][1]["fields"][0]["ty"] = next(f["ty"] for f in fields if f["name"] == "type")
        with self.assertRaisesRegex(ValueError, "guard.*type"):
            check_schema(self.crate)

    def test_unknown_runtime_guard_variant_is_rejected(self):
        guard = next(d for d in self.crate.decls if d and name(d) == "trogon_decider_runtime::stream::append_stream::StreamWritePrecondition")
        extra = copy.deepcopy(guard["kind"]["Enum"][0])
        extra["name"] = "FutureGuard"
        guard["kind"]["Enum"].append(extra)
        with self.assertRaisesRegex(ValueError, "runtime guard"):
            check_schema(self.crate)

    def test_runtime_guard_payload_type_change_is_rejected(self):
        guard = next(d for d in self.crate.decls if d and name(d) == "trogon_decider_runtime::stream::append_stream::StreamWritePrecondition")
        variant = next(v for v in guard["kind"]["Enum"] if v["name"] == "At")
        variant["fields"][0]["ty"] = next(f["ty"] for f in self.stored_event()["kind"]["Struct"] if f["name"] == "type")
        with self.assertRaisesRegex(ValueError, "runtime guard.*type"):
            check_schema(self.crate)

    def test_encoded_event_fields_follow_the_actual_mapper(self):
        mapping = codec_projection(self.crate)
        self.assertEqual(mapping.get("encodeEvent"), {
            "id": "e.id", "type": "e.type", "content": "e.content", "headers": "e.headers",
        })

    def test_constructor_retains_prepared_data_and_rejects_zero_revision(self):
        mapping = codec_projection(self.crate)
        self.assertEqual(mapping.get("newEntry"), {"zeroRevision": "Err", "keepsPrepared": True})

    def test_encoder_keeps_confirmation_and_uses_the_actual_schema_version(self):
        mapping = codec_projection(self.crate)
        self.assertEqual(mapping.get("encoderFields"), {"version": 1, "confirmed": "entry.confirmed"})

    def test_encoded_dto_is_derived_for_every_runtime_guard(self):
        lean = render_partial(self.crate)
        self.assertIn("def toStored ", lean)
        self.assertIn("entry.prepared.events.map encodeEvent", lean)
        self.assertIn("version := 1", lean)
        self.assertIn("confirmed := entry.confirmed", lean)
        self.assertIn("| .any => .error .invalid", lean)
        self.assertIn("| .streamExists => .error .invalid", lean)

    def test_caller_helpers_match_actual_source_fields(self):
        self.assertIsNone(validate_caller_accessors(self.crate))

    def test_prepared_equality_cannot_ignore_the_event_batch(self):
        from symbolic import Interpreter
        interpreter = Interpreter(self.crate)
        prepared_id, _ = interpreter.declaration(RECORD + "::PreparedWakeup")
        equality = next(f for f in self.crate.functions if f and name(f) == RECORD + "::eq"
                        and interpreter.ty(interpreter.ty(f["signature"]["inputs"][0])["Ref"][1])["Adt"]["id"] == prepared_id)
        def change(block):
            for statement in block["statements"]:
                kind = statement["kind"]
                if isinstance(kind, dict) and "Call" in kind:
                    call = kind["Call"]["call"]
                    if name(self.crate.functions[call["func"]["Regular"]["kind"]["Fun"]]) == "alloc::vec::partial_eq::eq":
                        call["args"][1] = copy.deepcopy(call["args"][0])
                        return True
                if isinstance(kind, dict) and "Switch" in kind:
                    for branch in kind["Switch"]["branches"]:
                        if change(branch):
                            return True
            return False
        self.assertTrue(change(equality["body"]["Structured"]["body"]))
        with self.assertRaisesRegex(ValueError, "equality field flow"):
            validate_caller_accessors(self.crate)

    def hash_set_call(self, suffix):
        def search(block):
            for offset, statement in enumerate(block["statements"]):
                kind = statement["kind"]
                if isinstance(kind, dict) and "Call" in kind:
                    target = kind["Call"]["call"]["func"].get("Regular", {}).get("kind", {})
                    if "Fun" in target and name(self.crate.functions[target["Fun"]]) == "std::collections::hash::set::" + suffix:
                        return block, offset
                if isinstance(kind, dict) and "Switch" in kind:
                    for branch in kind["Switch"]["branches"]:
                        found = search(branch)
                        if found:
                            return found
            return None
        for function in self.crate.functions:
            if function and isinstance(function.get("body"), dict) and "Structured" in function["body"]:
                found = search(function["body"]["Structured"]["body"])
                if found:
                    return found
        self.fail("compiler HashSet call not found: " + suffix)

    def test_extra_ignored_header_set_insertion_is_rejected(self):
        block, offset = self.hash_set_call("insert")
        block["statements"].insert(offset, copy.deepcopy(block["statements"][offset]))
        with self.assertRaisesRegex(ValueError, "Unsupported.*HashSet.*effect"):
            render_partial(self.crate)

    def test_extra_header_set_construction_is_rejected(self):
        block, offset = self.hash_set_call("new")
        block["statements"].insert(offset, copy.deepcopy(block["statements"][offset]))
        with self.assertRaisesRegex(ValueError, "Unsupported.*HashSet.*effect"):
            render_partial(self.crate)

    def test_header_set_cannot_be_mutated_before_duplicate_iteration(self):
        from symbolic import Atom, Interpreter
        interpreter = Interpreter(self.crate)
        created, created_offset = self.hash_set_call("new")
        inserted, inserted_offset = self.hash_set_call("insert")
        new_target = created["statements"][created_offset]["kind"]["Call"]["call"]["func"]["Regular"]
        insert_target = inserted["statements"][inserted_offset]["kind"]["Call"]["call"]["func"]["Regular"]
        names = interpreter.call(new_target, [])
        with self.assertRaisesRegex(ValueError, "Unsupported HashSet insertion effect outside duplicate predicate"):
            interpreter.call(insert_target, [names, Atom("constant")])

    def test_header_set_cannot_be_shared_by_the_whole_record_decoder(self):
        block, offset = self.hash_set_call("new")
        creation = block["statements"].pop(offset)
        decoder = next(function for function in self.crate.functions if function and name(function) == RECORD + "::decode")
        decoder["body"]["Structured"]["body"]["statements"].insert(0, creation)
        with self.assertRaisesRegex(ValueError, "Unsupported HashSet construction effect outside per-event decoder"):
            render_partial(self.crate)


if __name__ == "__main__":
    unittest.main()
