"""Check the journal laws and refute each broken guard with a concrete decision."""

import os
import unittest

import evidence
import repository_checks


@unittest.skipUnless(
    os.environ.get("VERIFY_REPOSITORY_LEAN") == "1", "requires the pinned Lean toolchain"
)
class JournalLaws(unittest.TestCase):
    def test_axiom_free_laws(self):
        program = evidence.programs()["journal-lean"]
        output = evidence.execute(program, 60).decode()
        evidence.observe("lean", output)
        self.assertEqual(
            set(output.splitlines()),
            {
                f"'VerificationJournal.{law}' does not depend on any axioms"
                for law in evidence.LAWS
            },
        )

    def test_mutated_guards(self):
        source = (evidence.ROOT / evidence.LEAN).read_text()
        definitions, separator, _ = source.partition("\ntheorem stale ")
        self.assertTrue(separator)
        definitions += "\nend VerificationJournal\nopen VerificationJournal\n"
        cases = [
            (
                "lostReply",
                "else find rest id",
                "else find rest d.command",
                "lookup [Decision.mk 2 11 4 [] (some 7), Decision.mk 1 10 2 [3] none] 1 10 = .replay 2",
            ),
            (
                "differentIntent",
                "d.intent = intent",
                "d.intent ≤ intent",
                "lookup [Decision.mk 1 10 2 [3] none] 1 11 = .conflict",
            ),
            (
                "overBudget",
                "cost ≤ remaining",
                "cost ≤ remaining + cost",
                "reserve 20 40 = none",
            ),
            (
                "lateSubmission",
                "now < l.expiresAt",
                "now ≤ l.expiresAt",
                "¬ (Lease.mk 3 1 15).live 3 1 15",
            ),
            (
                "oldTimer",
                "due = l.expiresAt",
                "due ≤ l.expiresAt",
                "¬ (Lease.mk 3 1 20).expire 1 15 21",
            ),
            (
                "oldGeneration",
                "generation = l.generation ∧ now",
                "generation ≤ l.generation ∧ now",
                "¬ (Lease.mk 3 2 20).live 3 1 16",
            ),
            (
                "oldTimerGeneration",
                "generation = l.generation ∧ due",
                "generation ≤ l.generation ∧ due",
                "¬ (Lease.mk 3 2 20).expire 1 20 20",
            ),
            (
                "withdrawnEvidence",
                "then false else eligible pin rest",
                "then true else eligible pin rest",
                "eligible 7 [Decision.mk 2 11 4 [] (some 7)] = false",
            ),
        ]
        for name, guard, mutant, statement in cases:
            with self.subTest(guard=name):
                self.assertEqual(definitions.count(guard), 1)
                witness = f"\ntheorem {name} : {statement} := by decide\n"
                spec = {"theorems": [name], "file": "model", "control": "mutant"}
                files = {
                    "model": (definitions + witness).encode(),
                    "mutant": (definitions.replace(guard, mutant) + witness).encode(),
                }
                _, _, observed = repository_checks._lean(spec, files)
                self.assertEqual(observed["refuted"], name)
