import copy
from pathlib import Path
import tempfile
from unittest.mock import patch
import unittest

from factory_results import ACCEPT, ACCEPT_TWO, ASSERTIONS, CLASSIFY_ONE, CLASSIFY_TWO, CLASSIFY_ZERO, COVERS, FAILURES, PIN, PREFIX, validate
from setup import ASSET


def exported(control="baseline"):
    harnesses = []
    selected = set(ASSERTIONS) if control == "baseline" else {name for name, _ in FAILURES[control]}
    for name, descriptions in ASSERTIONS.items():
        if name not in selected:
            continue
        checks = [{"function": PREFIX + name, "category": "assertion", "description": description,
                   "status": "Failure" if (name, description) in FAILURES[control] else "Success"}
                  for description in sorted(descriptions)]
        checks += [{"function": PREFIX + name, "category": "cover", "description": description, "status": "Satisfied"}
                   for description in sorted(COVERS[name])]
        for index, check in enumerate(checks):
            check["id"] = index
        harnesses.append({"harness_id": PREFIX + name, "checks": checks,
                          "status": "Failure" if any(n == name for n, _ in FAILURES[control]) else "Success"})
    count = len(selected)
    failed = len({n for n, _ in FAILURES[control]})
    return {"metadata": {"kani_version": PIN["kani"], "target": ASSET["target"]},
            "tools": {"rustc": PIN["rustc"], "cbmc": PIN["cbmc"]},
            "harness_metadata": [{"pretty_name": h["harness_id"], "attributes": {"kind": "Proof", "should_panic": False},
                                  "is_automatically_generated": False} for h in harnesses],
            "verification_results": {"summary": {"status": "completed", "total_harnesses": count, "executed": count,
                                                 "failed": failed, "successful": count-failed}, "results": harnesses}}


class FactoryFalseSuccessControls(unittest.TestCase):
    def test_all_expected_mutations_require_exact_failed_properties(self):
        for control in FAILURES:
            with self.subTest(control=control):
                validate(exported(control), 0 if control == "baseline" else 1, control)
        for control in set(FAILURES) - {"baseline"}:
            with self.assertRaises(ValueError):
                validate(exported(), 1, control)

    def test_omitting_classification_or_later_event_witnesses_is_rejected(self):
        data = exported()
        data["verification_results"]["results"].pop()
        with self.assertRaises(ValueError):
            validate(data, 0)
        for name in ("mismatched_event_id_is_rejected", "empty_event_type_is_rejected"):
            data = exported()
            harness = next(h for h in data["verification_results"]["results"] if h["harness_id"] == PREFIX + name)
            harness["checks"] = [c for c in harness["checks"] if "second" not in c["description"]]
            with self.assertRaises(ValueError):
                validate(data, 0)

    def test_unsupported_or_unwinding_failure_cannot_stand_in_for_a_mutant(self):
        for category in ("unwind", "unsupported", "assertion"):
            data = exported("factory-xor")
            data["verification_results"]["results"][0]["checks"].append(
                {"id": 999, "function": "library", "category": category, "description": "unexpected", "status": "Failure"})
            with self.assertRaises(ValueError):
                validate(data, 1, "factory-xor")

    def test_unchecked_assertions_and_incomplete_covers_are_rejected(self):
        for status in ("Unreachable", "Undetermined", "Unknown"):
            data = exported()
            data["verification_results"]["results"][0]["checks"][0]["status"] = status
            with self.assertRaises(ValueError):
                validate(data, 0)
        for status in ("Unreachable", "Unsatisfiable", "Success"):
            data = exported()
            check = next(c for c in data["verification_results"]["results"][0]["checks"] if c["category"] == "cover")
            check["status"] = status
            with self.assertRaises(ValueError):
                validate(data, 0)

    def test_duplicate_harness_and_contradictory_summary_are_rejected(self):
        data = exported()
        data["verification_results"]["results"][1] = copy.deepcopy(data["verification_results"]["results"][0])
        with self.assertRaises(ValueError):
            validate(data, 0)
        data = exported()
        data["verification_results"]["summary"]["executed"] -= 1
        with self.assertRaises(ValueError):
            validate(data, 0)

    def test_a_different_mutant_or_wrong_failure_is_rejected(self):
        with self.assertRaises(ValueError):
            validate(exported("factory-empty"), 1, "factory-xor")
        with self.assertRaises(ValueError):
            validate(exported("factory-xor"), 1, "factory-identity")

    def test_omitting_either_preservation_partition_is_rejected(self):
        for name in (ACCEPT, ACCEPT_TWO):
            data = exported()
            data["verification_results"]["results"] = [
                harness for harness in data["verification_results"]["results"]
                if harness["harness_id"] != PREFIX + name
            ]
            with self.assertRaises(ValueError):
                validate(data, 0)

    def test_conditional_fields_require_unconditional_classification_and_real_ok_witnesses(self):
        for name in (CLASSIFY_ZERO, CLASSIFY_ONE, CLASSIFY_TWO):
            data = exported()
            data["verification_results"]["results"] = [
                harness for harness in data["verification_results"]["results"]
                if harness["harness_id"] != PREFIX + name
            ]
            with self.assertRaises(ValueError):
                validate(data, 0)
        for name in (CLASSIFY_ONE, CLASSIFY_TWO):
            data = exported()
            harness = next(h for h in data["verification_results"]["results"]
                           if h["harness_id"] == PREFIX + name)
            next(c for c in harness["checks"] if c["category"] == "assertion")["status"] = "Unreachable"
            with self.assertRaises(ValueError):
                validate(data, 0)
        for name in (ACCEPT, ACCEPT_TWO):
            data = exported()
            harness = next(h for h in data["verification_results"]["results"]
                           if h["harness_id"] == PREFIX + name)
            next(c for c in harness["checks"] if c["category"] == "cover")["status"] = "Unsatisfiable"
            with self.assertRaises(ValueError):
                validate(data, 0)

    def test_payload_mutation_must_fail_both_preservation_partitions(self):
        data = exported("factory-payload")
        second = next(h for h in data["verification_results"]["results"]
                      if h["harness_id"] == PREFIX + ACCEPT_TWO)
        for check in second["checks"]:
            if check["status"] == "Failure":
                check["status"] = "Success"
        second["status"] = "Success"
        with self.assertRaises(ValueError):
            validate(data, 1, "factory-payload")

    def test_wrong_tools_target_or_proof_metadata_are_rejected(self):
        for mutate in (
            lambda data: data["metadata"].update(target="wasm32-unknown-unknown"),
            lambda data: data["tools"].update(cbmc="unexpected"),
            lambda data: data["harness_metadata"][0]["attributes"].update(should_panic=True),
        ):
            data = exported()
            mutate(data)
            with self.assertRaises(ValueError):
                validate(data, 0)


class BackendQualificationControls(unittest.TestCase):
    def test_unqualified_backend_erases_stale_success_and_never_runs_green_solver(self):
        import factory_verify
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / "factory.json"
            output.write_text('{"status":"verified"}')
            private = Path(temporary) / "private"
            with patch.object(factory_verify, "OUTPUT", output), \
                    patch.object(factory_verify, "PRIVATE", private), \
                    patch.object(factory_verify, "check") as check, \
                    patch.object(factory_verify, "run", return_value=0) as run, \
                    patch.object(factory_verify, "validate", return_value={"status": "verified"}) as validate:
                with self.assertRaisesRegex(factory_verify.UnqualifiedBackend, "unqualified"):
                    factory_verify.verify()
            self.assertFalse(output.exists())
            check.assert_not_called()
            run.assert_not_called()
            validate.assert_not_called()


class AnalysisConfigurationControls(unittest.TestCase):
    def test_pinned_mir_setting_handles_empty_inherited_flags(self):
        from factory_verify import MIR_FLAG, analysis_environment
        with patch.dict("os.environ", {"RUSTFLAGS": ""}, clear=True):
            env = analysis_environment()
        self.assertEqual(env["RUSTFLAGS"], MIR_FLAG)
        self.assertNotIn("CARGO_ENCODED_RUSTFLAGS", env)

    def test_supplied_environment_flags_are_preserved_with_the_requested_analysis_setting(self):
        from factory_verify import MIR_FLAG, analysis_environment
        encoded = "-Cdebuginfo=0\x1f--cfg\x1fexisting_setting"
        with patch.dict("os.environ", {
            "RUSTFLAGS": "-Coverflow-checks=yes",
            "CARGO_ENCODED_RUSTFLAGS": encoded,
        }, clear=True):
            env = analysis_environment()
        self.assertEqual(env["CARGO_ENCODED_RUSTFLAGS"], encoded + "\x1f" + MIR_FLAG)
        self.assertEqual(env["RUSTFLAGS"], "-Coverflow-checks=yes " + MIR_FLAG)


if __name__ == "__main__":
    unittest.main()
