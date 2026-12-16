"""Serialization may reuse only the mapper whose field flow was projected."""
import copy
import os
from pathlib import Path
import unittest

from project import codec_projection
from render import expression, render_partial
from source import RECORD, load, name
from symbolic import Atom, Interpreter, Sequence, Value


class MapperConsistencyTests(unittest.TestCase):
    def setUp(self):
        self.crate = load(Path(os.environ["JOURNAL_RECORD_LLBC"]))

    def alternative_mapper(self, drop_payload=False):
        interpreter = Interpreter(self.crate)
        stored_event, _ = interpreter.declaration(RECORD + "::StoredEvent")
        mapper = next(function for function in self.crate.functions
                      if function and name(function) == RECORD + "::encode::call_mut"
                      and interpreter.ty(function["signature"]["output"]).get("Adt", {}).get("id") == stored_event)
        canonical = copy.deepcopy(mapper)
        owner = copy.deepcopy(interpreter.ty(mapper["signature"]["inputs"][0]))
        closure = copy.deepcopy(interpreter.ty(owner["Ref"][1]))
        original_closure = closure["Adt"]["id"]
        closure["Adt"]["id"] = len(self.crate.decls)
        declaration = copy.deepcopy(self.crate.decls[original_closure])
        declaration["def_id"] = closure["Adt"]["id"]
        self.crate.decls.append(declaration)
        next_type = max(interpreter.types) + 1
        owner["Ref"][1] = {"Value": [next_type, closure]}
        canonical["signature"]["inputs"][0] = {"Value": [next_type + 1, owner]}
        canonical["def_id"] = len(self.crate.functions)
        self.crate.functions.append(canonical)
        for part in mapper["item_meta"]["name"]:
            if part.get("Ident", [None])[0] == "encode":
                part["Ident"][0] = "serialized_events"
        if drop_payload:
            empty_vector = {"item_meta": {"name": [
                {"Ident": [part, 0]} for part in "alloc::vec::new".split("::")
            ]}}
            empty_id = len(self.crate.functions)
            self.crate.functions.append(empty_vector)
            calls = [statement["kind"]["Call"]["call"]
                     for statement in mapper["body"]["Structured"]["body"]["statements"]
                     if isinstance(statement["kind"], dict) and "Call" in statement["kind"]]
            payload_clone, = [call for call in calls if name(self.crate.functions[
                call["func"]["Regular"]["kind"]["Fun"]]) == "alloc::vec::clone"]
            payload_clone["func"]["Regular"]["kind"]["Fun"] = empty_id
            payload_clone["args"] = []

    def test_same_named_header_sequence_cannot_hide_changed_items(self):
        mapped = codec_projection(self.crate)["encodeEventSource"]
        fields = (*mapped.fields[:-1], Sequence("e.headers", Value(0, "Tuple", (Atom("h.2"), Atom("h.1")))))
        changed = Value(mapped.adt, mapped.variant, fields)
        with self.assertRaisesRegex(ValueError, "Encoded event mapper field flow"):
            expression(self.crate, ("map", Sequence("events", None), changed))

    def test_every_serialized_field_must_match_canonical_field_flow(self):
        mapped = codec_projection(self.crate)["encodeEventSource"]
        for offset, field in enumerate(self.crate.decls[mapped.adt]["kind"]["Struct"]):
            with self.subTest(field=field["name"]):
                fields = list(mapped.fields)
                fields[offset] = Atom("changed")
                changed = Value(mapped.adt, mapped.variant, tuple(fields))
                with self.assertRaisesRegex(ValueError, "Encoded event mapper field flow"):
                    expression(self.crate, ("map", Sequence("events", None), changed))

    def test_separate_identical_serialization_mapper_is_accepted(self):
        expected = render_partial(self.crate)
        self.alternative_mapper()
        self.assertEqual(codec_projection(self.crate)["encodeEvent"]["content"], "e.content")
        self.assertEqual(render_partial(self.crate), expected)

    def test_separate_payload_dropping_mapper_cannot_reuse_encode_event(self):
        self.alternative_mapper(drop_payload=True)
        self.assertEqual(codec_projection(self.crate)["encodeEvent"]["content"], "e.content")
        with self.assertRaisesRegex(ValueError, "Encoded event mapper field flow"):
            render_partial(self.crate)


if __name__ == "__main__":
    unittest.main()
