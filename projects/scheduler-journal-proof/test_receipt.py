"""Independent freshness and trust-boundary controls for the receipt gate."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from extract import CONTROLS, digest, files, prepare
from verify import CHECKER_SOURCES, GENERATED, audit, result, theorem_names, validate


def diagnostic(text):
    return json.dumps({"severity": "information", "data": text}) + "\n"


class AxiomTests(unittest.TestCase):
    def test_only_precisely_allowed_kernel_axioms_are_accepted(self):
        accepted = diagnostic("'SchedulerJournal.law' depends on axioms: [propext, Classical.choice, Quot.sound]")
        self.assertEqual(audit(accepted, ["law"]), {"law": ["propext", "Classical.choice", "Quot.sound"]})

    def test_sorry_and_domain_axioms_are_rejected(self):
        for axiom in ["sorryAx", "journalCorrect", "Lean.ofReduceBool", "Classical.otherChoice"]:
            with self.subTest(axiom=axiom), self.assertRaisesRegex(ValueError, "axiom"):
                audit(diagnostic("'SchedulerJournal.law' depends on axioms: [" + axiom + "]"), ["law"])

    def test_missing_duplicate_and_unexpected_theorems_are_rejected(self):
        message = diagnostic("'SchedulerJournal.law' does not depend on any axioms")
        for text, expected in [("", ["law"]), (message + message, ["law"]), (message, ["other"])]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                audit(text, expected)


class FreshnessTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.requirements = patch("verify.REQUIRED_THEOREMS", {"law"})
        self.requirements.start()
        self.addCleanup(self.requirements.stop)
        self.recovery_requirements = patch("verify.REQUIRED_RECOVERY_THEOREMS", {"recoveryLaw"})
        self.recovery_requirements.start()
        self.addCleanup(self.recovery_requirements.stop)
        self.identity = {"files_sha256": {"source.rs": "source", "project.py": "projector"}}
        for filename in GENERATED:
            path = self.root / filename
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("fixture\n")
        (self.root / "Properties.lean").write_text("theorem law : True := by trivial\n")
        self.identity["files_sha256"]["projects/scheduler-journal-proof/Properties.lean"] = digest(self.root / "Properties.lean")
        (self.root / "RecoveryProperties.lean").write_text("theorem recoveryLaw : True := by trivial\n")
        self.identity["files_sha256"]["projects/scheduler-journal-proof/RecoveryProperties.lean"] = digest(self.root / "RecoveryProperties.lean")
        (self.root / "axioms.jsonl").write_text(diagnostic("'SchedulerJournal.law' does not depend on any axioms") + diagnostic("'SchedulerJournal.recoveryLaw' does not depend on any axioms"))
        controls = {}
        for control in CONTROLS:
            outcome = {"stage": "projection", "reason": "source change rejected by supported projection",
                       "mutated_compiler_sha256": digest(self.root / control / "mutant.llbc")}
            (self.root / control / "control.json").write_text(json.dumps(outcome))
            controls[control] = outcome
        for checker, source in CHECKER_SOURCES.items():
            (self.root / (checker + ".lean")).write_text(source)
            message = (diagnostic("'SchedulerJournal.checkerAxiom' depends on axioms: [SchedulerJournal.injected]")
                       if checker == "domainAxiom" else json.dumps({"severity": "error", "data": "sorry" if checker == "sorry" else "False"}) + "\n")
            (self.root / (checker + ".jsonl")).write_text(message)
        self.contracts = {"inspect": ["finite sequences"], "caller": ["external effects"]}
        report = result(self.identity, "0123456789abcdef", {"law": [], "recoveryLaw": []}, controls, self.contracts, self.root)
        self.save(report)
        self.patcher = patch("verify.contract_inventory", return_value=self.contracts)
        self.patcher.start()
        self.addCleanup(self.patcher.stop)

    def save(self, report):
        (self.root / "result.json").write_text(json.dumps(report))

    def report(self):
        return json.loads((self.root / "result.json").read_text())

    def test_valid_receipt_retains_actual_verified_revision(self):
        validate(self.identity, self.root)
        self.assertEqual(self.report()["verified_revision"], "0123456789abcdef")

    def test_changed_source_and_projector_inputs_are_stale(self):
        for field in ["source.rs", "project.py"]:
            changed = json.loads(json.dumps(self.identity))
            changed["files_sha256"][field] = "changed"
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "Stale"):
                validate(changed, self.root)

    def test_copied_properties_match_the_recorded_original_source(self):
        copied = self.root / "Properties.lean"
        copied.write_text("theorem law : True := by exact True.intro\n")
        report = self.report()
        report["generated_sha256"]["Properties.lean"] = digest(copied)
        self.save(report)
        with self.assertRaisesRegex(ValueError, "Copied.*properties"):
            validate(self.identity, self.root)

    def test_recovery_properties_are_bound_to_the_recorded_source(self):
        copied = self.root / "RecoveryProperties.lean"
        copied.write_text("theorem recoveryLaw : True := by exact True.intro\n")
        report = self.report()
        report["generated_sha256"]["RecoveryProperties.lean"] = digest(copied)
        self.save(report)
        with self.assertRaisesRegex(ValueError, "Copied.*properties"):
            validate(self.identity, self.root)

    def test_recovery_theorem_cannot_disappear_from_its_module(self):
        from verify import property_theorems
        (self.root / "RecoveryProperties.lean").write_text("theorem unrelated : True := by trivial\n")
        with self.assertRaisesRegex(ValueError, "required.*obligations"):
            property_theorems(self.root)

    def test_duplicate_theorems_across_modules_are_rejected(self):
        from verify import property_theorems
        with (self.root / "RecoveryProperties.lean").open("a") as stream:
            stream.write("theorem law : True := by trivial\n")
        with self.assertRaisesRegex(ValueError, "Duplicate theorem across"):
            property_theorems(self.root)

    def test_changed_generated_artifact_is_rejected(self):
        (self.root / "Source.lean").write_text("changed")
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            validate(self.identity, self.root)

    def test_changed_mutant_compiler_artifact_is_rejected(self):
        control = next(iter(CONTROLS))
        (self.root / control / "mutant.llbc").write_text("changed")
        with self.assertRaisesRegex(ValueError, "mutation artifact"):
            validate(self.identity, self.root)

    def test_missing_control_is_rejected(self):
        report = self.report()
        del report["rejected_rust_source_mutations"][next(iter(CONTROLS))]
        self.save(report)
        with self.assertRaisesRegex(ValueError, "Missing"):
            validate(self.identity, self.root)

    def test_changed_trust_contract_or_assumptions_are_rejected(self):
        for field in ["library_contracts", "assumptions"]:
            original = self.report()
            changed = json.loads(json.dumps(original))
            changed[field] = []
            self.save(changed)
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "inconsistent"):
                validate(self.identity, self.root)
            self.save(original)

    def test_missing_axiom_inventory_is_rejected(self):
        (self.root / "axioms.jsonl").write_text("")
        with self.assertRaisesRegex(ValueError, "inventory"):
            validate(self.identity, self.root)

    def test_deleted_required_theorem_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "required.*obligations"):
            theorem_names("theorem helper : True := by trivial\n")

    def test_relative_internal_source_file_symlink_is_retained(self):
        target = self.root / "target.rs"
        target.write_text("source")
        link = self.root / "linked.rs"
        link.symlink_to("target.rs")
        self.assertIn(link, list(files(self.root)))
        self.assertEqual(digest(link), digest(target))

    def test_external_source_file_symlink_is_rejected(self):
        (self.root / "external.rs").symlink_to("../outside.rs")
        with self.assertRaisesRegex(ValueError, "external"):
            list(files(self.root))

    def test_relative_file_symlink_escape_chain_is_rejected(self):
        with tempfile.TemporaryDirectory() as outside:
            target = Path(outside) / "external.rs"
            target.write_text("external source")
            import os
            (self.root / "second.rs").symlink_to(os.path.relpath(target, self.root))
            (self.root / "first.rs").symlink_to("second.rs")
            with self.assertRaisesRegex(ValueError, "external"):
                list(files(self.root))

    def test_snapshot_preserves_relative_file_symlink_identity(self):
        source = self.root / "source"
        source.mkdir()
        (source / "original.rs").write_text("source")
        (source / "alias.rs").symlink_to("original.rs")
        destination = self.root / "snapshot"
        with patch("extract.WORKSPACE", source):
            prepare(destination)
        self.assertTrue((destination / "alias.rs").is_symlink())
        self.assertEqual((destination / "alias.rs").readlink(), Path("original.rs"))
        self.assertEqual(digest(destination / "alias.rs"), digest(source / "alias.rs"))

    def test_source_module_named_target_is_hashed_and_copied(self):
        source = self.root / "module-source"
        (source / "src/target").mkdir(parents=True)
        module = source / "src/target/constants.rs"
        module.write_text("const LIMIT: usize = 1;")
        self.assertIn(module, list(files(source)))
        with patch("extract.WORKSPACE", source):
            prepare(self.root / "module-snapshot")
        self.assertEqual((self.root / "module-snapshot/src/target/constants.rs").read_text(), module.read_text())

    def test_source_directory_symlink_is_rejected(self):
        outside = self.root / "outside"
        outside.mkdir()
        (self.root / "alias").symlink_to(outside, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "directory symlink"):
            list(files(self.root))


if __name__ == "__main__":
    unittest.main()
