"""Negative controls for the source-bound generic recovery projection."""
import copy
from dataclasses import replace
import os
from pathlib import Path
import unittest

from caller import UnsupportedCaller
from recovery import Recovery, UnsupportedRecovery, render_recovery, recovery_contracts
from source import load, name


class RecoveryHarnessTests(unittest.TestCase):
    def environment(self):
        return {key: os.environ[key] for key in ("JOURNAL_RECOVERY_MIR", "JOURNAL_INSPECT_LLBC")}

    def model(self, text=None):
        environment = self.environment()
        return Recovery(text if text is not None else Path(environment["JOURNAL_RECOVERY_MIR"]).read_text(),
                        load(Path(environment["JOURNAL_INSPECT_LLBC"])))

    def text(self):
        return Path(self.environment()["JOURNAL_RECOVERY_MIR"]).read_text()

    def replace(self, before, after):
        text = self.text()
        self.assertEqual(text.count(before), 1)
        return self.model(text.replace(before, after))

    def test_missing_runner_variable_is_rejected(self):
        from unittest.mock import patch
        with patch.dict(os.environ, {}, clear=True):
            with self.assertRaises(KeyError):
                self.environment()

    def test_baseline_has_three_validated_suspension_sites(self):
        model = self.model()
        model.project()
        sites = {check[1] for check in model.pending_checks}
        self.assertEqual(len(sites), 3)

    def test_baseline_emits_original_requests_full_reads_and_actual_inspector(self):
        environment = self.environment()
        source = render_recovery(self.text(), load(Path(environment["JOURNAL_INSPECT_LLBC"])))
        self.assertIn("inspectWith sourceEventEq findPosition", source)
        self.assertIn("(.read (prepared).scheduleId (.beginning))", source)
        self.assertIn("(.append (prepared).scheduleId (.at (_guardPosition)) (prepared).events)", source)
        self.assertIn("(.append (prepared).scheduleId (.noStream) (prepared).events)", source)
        self.assertIn(".eraseDups", source)
        self.assertIn("recoveryValue ack 0", source)

    def test_contract_inventory_includes_backend_and_collection_boundaries(self):
        environment = self.environment()
        contracts = recovery_contracts(self.text(), load(Path(environment["JOURNAL_INSPECT_LLBC"])))
        self.assertIn("<S as StreamAppend<Id>>::append_stream", contracts)
        self.assertIn("<S as StreamRead<Id>>::read_stream", contracts)
        self.assertIn("<Vec<event::Event> as Clone>::clone", contracts)
        self.assertIn("HashSet::<EventId>::len", contracts)
        self.assertTrue(any(label.startswith("recover_append::inspect::<") for label in contracts))

    def test_all_successes_have_one_or_two_full_reads_and_at_most_one_append(self):
        def leaves(value):
            if value.kind == "if":
                yield from leaves(value.args[1])
                yield from leaves(value.args[2])
            else:
                yield value
        for branch in self.model().project().values():
            for leaf in leaves(branch):
                self.assertIn(leaf.kind, {"failure", "success"})
                actions = leaf.args[-1] if leaf.kind == "success" else leaf.args[0]
                reads = [action for action in actions if action.kind == "readAction"]
                appends = [action for action in actions if action.kind == "appendAction"]
                self.assertLessEqual(len(appends), 1)
                if leaf.kind == "success":
                    self.assertIn(len(reads), {1, 2})
                self.assertTrue(all(action.args[1].args[0] == "Beginning" for action in reads))

    def test_read_closure_cannot_hide_an_unpolled_append(self):
        model = self.model()
        reader = model.select("::{closure#0}::{closure#1}")
        original = "_0 = <S as StreamRead<Id>>::read_stream(copy _4, move _2) -> [return: bb1, unwind continue];"
        self.assertIn(original, reader.blocks[0])
        reader.blocks[0] = reader.blocks[0].replace(original, "_6 = Vec::<event::Event>::new() -> [return: bb2, unwind continue];")
        reader.blocks[2] = """_7 = AppendStreamRequest::<'_, Id> { stream_id: copy _5, stream_write_precondition: StreamWritePrecondition::Any, events: move _6 };
        _8 = <S as StreamAppend<Id>>::append_stream(copy _4, move _7) -> [return: bb3, unwind continue];"""
        reader.blocks[3] = original.replace("return: bb1", "return: bb4")
        reader.blocks[4] = "drop(_8) -> [return: bb1, unwind continue];"
        with self.assertRaisesRegex(UnsupportedRecovery, "recovery read closure contains an unsupported external effect"):
            model.project()

    def test_read_closure_cannot_hide_a_second_read(self):
        model = self.model()
        reader = model.select("::{closure#0}::{closure#1}")
        original = "_0 = <S as StreamRead<Id>>::read_stream(copy _4, move _2) -> [return: bb1, unwind continue];"
        self.assertIn(original, reader.blocks[0])
        reader.blocks[0] = reader.blocks[0].replace(original, original.replace("_0 =", "_6 =").replace("return: bb1", "return: bb2"))
        reader.blocks[2] = """_2 = ReadStreamRequest::<'_, Id> { stream_id: copy _5, from: move _3 };
        """ + original
        with self.assertRaisesRegex(UnsupportedRecovery, "unsupported recovery closure effect inventory"):
            model.project()

    def test_id_mapper_cannot_hide_a_call_before_returning_the_id(self):
        model = self.model()
        mapper = model.select("::{closure#0}::{closure#0}")
        mapper.blocks[0] = "_3 = Vec::<event::Event>::new() -> [return: bb1, unwind continue];"
        mapper.blocks[1] = "_0 = copy ((*_2).0: trogon_decider_codec::EventId); return;"
        with self.assertRaisesRegex(UnsupportedRecovery, "unsupported recovery closure call"):
            model.project()

    def test_inspection_closure_cannot_hide_a_call_before_inspecting(self):
        model = self.model()
        checker = model.select("::{closure#0}::{closure#2}")
        checker.blocks[2] = checker.blocks[0]
        checker.blocks[0] = "_7 = Vec::<event::Event>::new() -> [return: bb2, unwind continue];"
        with self.assertRaisesRegex(UnsupportedRecovery, "unsupported recovery closure call"):
            model.project()

    def test_unsupported_statement_is_rejected(self):
        model = self.model()
        body = model.select("::{closure#0}")
        body.blocks[0] = "StorageLive(_999);\n" + body.blocks[0]
        with self.assertRaisesRegex(UnsupportedRecovery, "unsupported MIR statement"):
            model.project()

    def test_unsupported_semantic_call_is_rejected(self):
        model = self.replace("HashSet::<EventId>::is_empty(move _9)", "unknown_check(move _9)")
        with self.assertRaisesRegex(UnsupportedRecovery, "unsupported recovery semantic call"):
            model.project()

    def test_id_mapper_cannot_select_envelope_type(self):
        model = self.replace("_0 = copy ((*_2).0: trogon_decider_codec::EventId);", "_0 = copy ((*_2).1: trogon_decider_codec::EventId);")
        with self.assertRaisesRegex(UnsupportedRecovery, "mapper does not select original event IDs"):
            model.project()

    def test_read_origin_cannot_change(self):
        model = self.replace("_3 = ReadFrom::Beginning;", "_3 = ReadFrom::Unknown;")
        with self.assertRaises(UnsupportedCaller):
            model.project()

    def test_inspection_cannot_substitute_original_for_id_set(self):
        model = self.replace("(copy _4, copy _5, move _3, copy _2)", "(copy _4, copy _4, move _3, copy _2)")
        with self.assertRaisesRegex(UnsupportedRecovery, "inspection changed the original request, ID set, or guard"):
            model.project()

    def test_coroutine_saved_field_must_be_declared(self):
        model = self.model()
        body = model.select("::{closure#0}")
        model.functions = tuple(replace(function, declarations=function.declarations.replace("_s7]", "unknown]"))
                                if function is body else function for function in model.functions)
        with self.assertRaisesRegex(UnsupportedCaller, "unsupported coroutine saved field"):
            model.project()

    def test_pending_cannot_resume_as_a_different_await(self):
        model = self.replace("discriminant((*_91)) = 3;", "discriminant((*_91)) = 4;")
        with self.assertRaisesRegex(UnsupportedCaller, "uninitialized|resumption changes"):
            model.project()

    def test_pending_cannot_restart_recovery(self):
        model = self.replace("discriminant((*_91)) = 3;", "discriminant((*_91)) = 0;")
        with self.assertRaisesRegex(UnsupportedCaller, "nested poll|resumption changes|pending path failed to resume"):
            model.project()

    def test_pending_cannot_modify_saved_original(self):
        model = self.model()
        body = model.select("::{closure#0}")
        body.blocks[21] = body.blocks[21].replace("return;", "(((*_91) as variant#3).1: &stream::append_stream::AppendStreamRequest<'_, Id>) = copy _95;\nreturn;")
        with self.assertRaisesRegex(UnsupportedCaller, "resumption changes"):
            model.project()

    def test_source_control_branch_mutation_changes_projected_program(self):
        before = self.model().project()
        after = self.replace("0: bb6, otherwise: bb9", "0: bb9, otherwise: bb6").project()
        self.assertNotEqual(before, after)

    def test_source_resend_guard_mutation_changes_projected_actions(self):
        model = self.replace("_47 = copy ((*_99).1: stream::append_stream::StreamWritePrecondition);", "_47 = StreamWritePrecondition::Any;")
        self.assertNotEqual(self.model().project(), model.project())

    def test_opaque_guard_source_is_rejected(self):
        environment = self.environment()
        crate = copy.deepcopy(load(Path(environment["JOURNAL_INSPECT_LLBC"])))
        for declaration in crate.decls:
            if declaration and name(declaration).endswith("::StreamWritePrecondition"):
                declaration["kind"] = "Opaque"
        with self.assertRaisesRegex(UnsupportedRecovery, "unsupported recovery guard discriminants"):
            Recovery(self.text(), crate)

    def test_changed_guard_discriminant_metadata_is_rejected(self):
        environment = self.environment()
        crate = copy.deepcopy(load(Path(environment["JOURNAL_INSPECT_LLBC"])))
        for declaration in crate.decls:
            if declaration and name(declaration).endswith("::StreamWritePrecondition"):
                declaration["kind"]["Enum"][2]["discriminant"] = {"Signed": ["Isize", "7"]}
        with self.assertRaisesRegex(UnsupportedRecovery, "guard payload or discriminant metadata"):
            Recovery(self.text(), crate)

    def test_opaque_read_request_is_rejected(self):
        environment = self.environment()
        crate = copy.deepcopy(load(Path(environment["JOURNAL_INSPECT_LLBC"])))
        for declaration in crate.decls:
            if declaration and name(declaration).endswith("::ReadStreamRequest"):
                # Charon interns shared type definitions in the first declaration.
                # Preserve that pool while isolating the opaque-layout mutation.
                crate.ir["testPreservedReadTypes"] = copy.deepcopy(declaration["kind"])
                declaration["kind"] = "Opaque"
        with self.assertRaisesRegex(UnsupportedRecovery, "read request source layout"):
            Recovery(self.text(), crate)

    def test_changed_read_origin_discriminant_metadata_is_rejected(self):
        environment = self.environment()
        crate = copy.deepcopy(load(Path(environment["JOURNAL_INSPECT_LLBC"])))
        for declaration in crate.decls:
            if declaration and name(declaration).endswith("::ReadFrom"):
                declaration["kind"]["Enum"][0]["discriminant"] = {"Signed": ["Isize", "7"]}
        with self.assertRaisesRegex(UnsupportedRecovery, "read origin payload or discriminant metadata"):
            Recovery(self.text(), crate)

    def test_context_transmute_requires_original_task_context(self):
        model = self.model()
        body = model.select("::{closure#0}")
        body.blocks[19] = body.blocks[19].replace("_33 = copy (_34.0: std::ptr::NonNull<std::task::Context<'_>>) as &mut std::task::Context<'_> (Transmute)", "_33 = copy _95 as &mut std::task::Context<'_> (Transmute)")
        with self.assertRaisesRegex(UnsupportedRecovery, "task-context transmute provenance"):
            model.project()

    def test_duplicate_saved_field_alias_is_rejected(self):
        model = self.model()
        body = model.select("::{closure#0}")
        model.functions = tuple(replace(function, declarations=function.declarations.replace("_s6, _s7]", "_s6, _s6]"))
                                if function is body else function for function in model.functions)
        with self.assertRaisesRegex(UnsupportedRecovery, "saved field alias or provenance"):
            model.project()

    def test_changed_guard_variant_order_is_rejected(self):
        environment = self.environment()
        crate = copy.deepcopy(load(Path(environment["JOURNAL_INSPECT_LLBC"])))
        for declaration in crate.decls:
            if declaration and name(declaration).endswith("::StreamWritePrecondition"):
                variants = declaration["kind"]["Enum"]
                variants[0], variants[2] = variants[2], variants[0]
        with self.assertRaisesRegex(UnsupportedRecovery, "unsupported recovery guard discriminants"):
            Recovery(self.text(), crate)


if __name__ == "__main__":
    unittest.main()
