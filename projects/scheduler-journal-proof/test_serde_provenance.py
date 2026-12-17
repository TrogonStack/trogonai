"""Stored DTO Serde contracts require supported compiler-derived implementations."""
import copy
import os
from pathlib import Path
import unittest

from project import check_schema
from source import RECORD, load, name
from symbolic import Interpreter


TRAITS = ("serde_core::ser::Serialize", "serde_core::de::Deserialize")
STORED = ("StoredWakeup", "StoredEvent", "ExactGuard")
ERROR = "Review unsupported journal Serde implementation"


class SerdeProvenanceTests(unittest.TestCase):
    def setUp(self):
        path = os.environ.get("JOURNAL_RECORD_LLBC", "projects/scheduler-journal-proof/.evidence/record.llbc")
        self.crate = load(Path(path))

    def implementation(self, short, trait):
        interpreter = Interpreter(self.crate)
        declaration, _ = interpreter.declaration(RECORD + "::" + short)
        trait_id, = (i for i, item in enumerate(self.crate.ir["trait_decls"]) if item and name(item) == trait)
        implementation, = (item for item in self.crate.ir["trait_impls"] if item
                           and item["impl_trait"]["id"] == trait_id
                           and interpreter.ty(item["impl_trait"]["generics"]["types"][0]).get("Adt", {}).get("id") == declaration)
        return implementation

    def test_original_derives_and_deserialize_lifetime_are_accepted(self):
        check_schema(self.crate)
        for short in STORED:
            implementation = self.implementation(short, TRAITS[1])
            self.assertEqual(len(implementation["generics"]["regions"]), 1)
            self.assertIsNone(implementation["methods"][1])

    def test_every_stored_dto_rejects_manual_serde_implementations(self):
        for short in STORED:
            for trait in TRAITS:
                with self.subTest(dto=short, trait=trait):
                    implementation = self.implementation(short, trait)
                    attributes = implementation["item_meta"]["attr_info"]["attributes"]
                    implementation["item_meta"]["attr_info"]["attributes"] = []
                    try:
                        with self.assertRaisesRegex(ValueError, ERROR):
                            check_schema(self.crate)
                    finally:
                        implementation["item_meta"]["attr_info"]["attributes"] = attributes

    def test_automatically_derived_attribute_cannot_hide_manual_source(self):
        implementation = self.implementation("StoredEvent", TRAITS[0])
        implementation["item_meta"]["source_text"] = "impl Serialize for StoredEvent { /* custom body */ }"
        with self.assertRaisesRegex(ValueError, ERROR):
            check_schema(self.crate)

    def test_derived_marker_at_a_non_derive_source_span_is_rejected(self):
        implementation = self.implementation("StoredEvent", TRAITS[0])
        interpreter = Interpreter(self.crate)
        _, declaration = interpreter.declaration(RECORD + "::StoredEvent")
        implementation["item_meta"]["span"] = copy.deepcopy(declaration["item_meta"]["span"])
        with self.assertRaisesRegex(ValueError, ERROR):
            check_schema(self.crate)

    def test_derive_token_must_match_the_compiler_retained_source(self):
        implementation = self.implementation("StoredEvent", TRAITS[0])
        span = implementation["item_meta"]["span"]["Untagged"]["data"]
        source, = [file for file in self.crate.ir["files"] if file["id"] == span["file_id"]]
        lines = source["contents"].splitlines()
        index = span["beg"]["line"] - 1
        lines[index] = lines[index][:span["beg"]["col"]] + "OtherName" + lines[index][span["end"]["col"]:]
        source["contents"] = "\n".join(lines) + "\n"
        with self.assertRaisesRegex(ValueError, ERROR):
            check_schema(self.crate)

    def test_missing_and_duplicate_implementations_are_rejected(self):
        for short in STORED:
            for trait in TRAITS:
                implementation = self.implementation(short, trait)
                index = self.crate.ir["trait_impls"].index(implementation)
                with self.subTest(dto=short, trait=trait, change="missing"):
                    self.crate.ir["trait_impls"][index] = None
                    try:
                        with self.assertRaisesRegex(ValueError, ERROR):
                            check_schema(self.crate)
                    finally:
                        self.crate.ir["trait_impls"][index] = implementation
                with self.subTest(dto=short, trait=trait, change="duplicate"):
                    self.crate.ir["trait_impls"].append(copy.deepcopy(implementation))
                    try:
                        with self.assertRaisesRegex(ValueError, ERROR):
                            check_schema(self.crate)
                    finally:
                        self.crate.ir["trait_impls"].pop()

    def test_serde_method_must_belong_to_the_selected_trait_implementation(self):
        implementation = self.implementation("StoredEvent", TRAITS[0])
        implementation["methods"][0]["kind"]["TraitMethod"][1] = 1
        with self.assertRaisesRegex(ValueError, ERROR):
            check_schema(self.crate)

    def test_serde_method_must_retain_the_derive_span_and_source_boundary(self):
        implementation = self.implementation("StoredEvent", TRAITS[1])
        function = self.crate.functions[implementation["methods"][0]["skip_binder"]["id"]]
        function["item_meta"]["source_text"] = "fn deserialize() { /* custom body */ }"
        with self.assertRaisesRegex(ValueError, ERROR):
            check_schema(self.crate)

    def test_an_override_of_deserialize_in_place_requires_review(self):
        implementation = self.implementation("StoredEvent", TRAITS[1])
        implementation["methods"][1] = copy.deepcopy(implementation["methods"][0])
        with self.assertRaisesRegex(ValueError, ERROR):
            check_schema(self.crate)

    def test_nonlocal_or_opaque_implementations_are_rejected(self):
        implementation = self.implementation("StoredEvent", TRAITS[0])
        for key, value in (("is_local", False), ("is_extern", True), ("opacity", "Opaque")):
            with self.subTest(metadata=key):
                previous = implementation["item_meta"][key]
                implementation["item_meta"][key] = value
                try:
                    with self.assertRaisesRegex(ValueError, ERROR):
                        check_schema(self.crate)
                finally:
                    implementation["item_meta"][key] = previous


if __name__ == "__main__":
    unittest.main()
