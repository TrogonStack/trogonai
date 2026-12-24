"""Check starter declarations and the named TLC mutation in a fresh directory."""

import json
import os
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

import evidence
import repository_checks as checks
import repository_inputs as sources
import repository_starter as starter


class JournalStarter(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.root = self.work / "new"
        self.spec, self.files = starter.tlc()
        for path, data in self.files.items():
            self.assertFalse(path.is_absolute())
            self.assertNotIn("..", path.parts)
            destination = self.root / path
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(data)

    def test_same_module_and_properties_with_only_the_guard_mutated(self):
        checks.validate([self.spec])
        inputs = sources.collect(self.root, self.spec)
        self.assertEqual({Path(k): v for k, v in inputs.files.items()}, self.files)
        guarded = inputs.files[self.spec["file"]].decode()
        broken = inputs.files[self.spec["control"]].decode()
        self.assertIn("MaxRetries = 2", guarded)
        self.assertIn("RefreshGuard = FALSE", guarded)
        self.assertIn("INVARIANTS\n    Bounded\n    AtMostOnce", guarded)
        self.assertIn("PROPERTY Settles", guarded)
        self.assertIn(b"WF_vars(Next)", inputs.files["verification/tlc/RetryGuard.tla"])
        self.assertEqual(
            broken,
            guarded.replace("expect: pass", "expect: violation AtMostOnce").replace(
                "RefreshGuard = FALSE", "RefreshGuard = TRUE"
            ),
        )

    @unittest.skipUnless(
        os.environ.get("VERIFY_TLC_STARTER") == "1", "requires Docker and TLC"
    )
    def test_untracked_pair_and_all_other_properties_of_the_mutation(self):
        store = self.work / "evidence"
        (row,) = checks.run(self.root, [self.spec], store)
        packet = json.loads(evidence.get(store, row["digest"]))
        checks.validate_packet(self.spec, packet, row)
        self.assertGreater(packet["observation"]["states"], 0)
        self.assertEqual(packet["observation"]["violation"], "AtMostOnce")

        # TLC stops on the first violation. Run the mutant again to completion
        # with just that invariant removed to check bounds and progress too.
        control = Path(self.spec["control"])
        remaining = control.with_name("Remaining.cfg")
        (self.root / remaining).write_bytes(
            self.files[control]
            .replace(b"expect: violation AtMostOnce", b"expect: pass")
            .replace(b"    AtMostOnce\n", b"")
        )
        output = checks._execute(
            (str(sources.TLC), str(remaining)), MISE_PROJECT_ROOT=str(self.root)
        )
        self.assertRegex(
            output, r"Remaining\.cfg: pass \([1-9][0-9,]* distinct states found\)"
        )
