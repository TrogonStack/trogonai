"""Vec<Event> cloning requires the actual Event Clone field flow."""
import copy
import os
from pathlib import Path
import unittest

from event_clone import validate_event_clone
from source import load, name


class EventCloneTests(unittest.TestCase):
    def setUp(self):
        self.crate = load(Path(os.environ.get("JOURNAL_INSPECT_LLBC", ".trogonai/analysis/journal-source-proof/inspect-final.llbc")))

    def test_actual_event_clone_preserves_all_envelope_fields(self):
        self.assertIsNone(validate_event_clone(self.crate))

    def test_event_clone_cannot_replace_payload_with_an_empty_vector(self):
        clone = next(function for function in self.crate.functions if function and
                     name(function) == "trogon_decider_runtime::event::clone")
        def mutate(block):
            for statement in block["statements"]:
                kind = statement["kind"]
                if isinstance(kind, dict) and "Call" in kind:
                    call = kind["Call"]["call"]
                    function = self.crate.functions[call["func"]["Regular"]["kind"]["Fun"]]
                    if name(function) == "alloc::vec::clone":
                        empty = copy.deepcopy(function)
                        empty["item_meta"]["name"] = [{"Ident": [part, 0]} for part in ["alloc", "vec", "new"]]
                        call["func"]["Regular"]["kind"]["Fun"] = len(self.crate.functions)
                        call["args"] = []
                        self.crate.functions.append(empty)
                        return True
                if isinstance(kind, dict) and "Switch" in kind:
                    if any(mutate(branch) for branch in kind["Switch"]["branches"]):
                        return True
            return False
        self.assertTrue(mutate(clone["body"]["Structured"]["body"]))
        with self.assertRaisesRegex(ValueError, "Event::clone field flow"):
            validate_event_clone(self.crate)


if __name__ == "__main__":
    unittest.main()
