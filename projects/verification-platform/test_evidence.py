import os
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import evidence as ev


def lean():
    return "\n".join(
        f"'VerificationJournal.{name}' does not depend on any axioms"
        for name in ev.LAWS
    )


class EvidenceTest(unittest.TestCase):
    def test_lean_inventory(self):
        for output in (
            lean().splitlines()[0],
            lean() + "\nsorry",
            lean() + "\n" + lean(),
        ):
            with self.assertRaises(ValueError):
                ev.observe("lean", output)

    def test_tlc_checks_named_defects(self):
        output = "\n".join(
            f"ok    {ev.MODEL}/{case}.cfg: {result} (16 distinct states found)"
            for case, result in ev.TLC.items()
        )
        self.assertEqual(ev.observe("tlc", output)["inventory"], ["ProjectGuard"])
        for bad in (
            output.replace("NoStaleApproval", "Unrelated"),
            output.replace("16 distinct", "0 distinct"),
            output.splitlines()[0],
        ):
            with self.assertRaises(ValueError):
                ev.observe("tlc", bad)

    def test_hydro_refuses_ci_before_launch(self):
        with patch.dict(os.environ, {"CI": "1"}), patch("subprocess.Popen") as launch:
            with self.assertRaises(ValueError):
                ev.execute(ev.programs()["hydro"], 1)
            launch.assert_not_called()

    def test_zero_hydro_executions_cannot_pass(self):
        with self.assertRaises(ValueError):
            ev.observe("hydro", "test result: ok. 0 passed; 0 failed;")

    @patch("evidence.execute", return_value=lean().encode())
    def test_readback_and_invalidation(self, _execute):
        with TemporaryDirectory() as folder:
            store = Path(folder)
            key = ev.collect(store, "journal-lean", 1)
            packet = ev.inspect(store, key)
            self.assertEqual(packet["changed"], [])
            inputs = dict(packet["inputs"], **{ev.LEAN: "new"})
            with patch("evidence.fingerprint", return_value=inputs):
                self.assertEqual(ev.inspect(store, key)["changed"], [ev.LEAN])
            (store / packet["output"]).write_bytes(b"changed")
            with self.assertRaises(ValueError):
                ev.inspect(store, key)

    @patch("evidence.execute", return_value=lean().encode())
    def test_changing_inputs_prevent_receipt(self, _execute):
        with (
            TemporaryDirectory() as folder,
            patch("evidence.fingerprint", side_effect=[{"a": "1"}, {"a": "2"}]),
        ):
            with self.assertRaises(ValueError):
                ev.collect(Path(folder), "journal-lean", 1)
            self.assertEqual(list(Path(folder).iterdir()), [])

    def test_keys_are_digests(self):
        with self.assertRaises(ValueError):
            ev.get(Path("."), "../catalog.json")
