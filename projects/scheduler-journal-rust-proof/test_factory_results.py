import copy
from pathlib import Path
import tempfile
from unittest.mock import patch
import unittest

from factory_results import ACCEPT, ACCEPT_TWO, ASSERTIONS, CLASSIFY_ONE, CLASSIFY_TWO, CLASSIFY_ZERO, COVERS, FAILURES, PIN, PREFIX, validate, validate_harness
from setup import ASSET


def real_bounds_guards(name):
    return [{"id": identifier, "function": PREFIX + name, "category": "assertion", "status": "Success",
             "description": "index out of bounds: the length is less than or equal to the given index",
             "location": {"file": "crates/scheduler/trogon-scheduler/src/processor/execution/wakeup/journal/record.rs",
                          "line": line, "column": column}}
            for identifier, line, column in [(18, "347", "21"), (19, "348", "21"),
                                             (26, "375", "29"), (30, "389", "64")]]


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
        if name in {ACCEPT, ACCEPT_TWO}:
            checks += real_bounds_guards(name)
        harnesses.append({"harness_id": PREFIX + name, "checks": checks,
                          "status": "Failure" if any(n == name for n, _ in FAILURES[control]) else "Success"})
    count = len(selected)
    failed = len({n for n, _ in FAILURES[control]})
    return {"metadata": {"kani_version": PIN["kani"], "target": ASSET["target"]},
            "tools": {"rustc": PIN["rustc"], "cbmc": PIN["cbmc"]},
            "harness_metadata": [{"pretty_name": h["harness_id"], "attributes": {"kind": "Proof", "should_panic": False},
                                  "is_automatically_generated": False,
                                  "source": {"file": "crates/scheduler/trogon-scheduler/src/processor/execution/wakeup/journal/record.rs",
                                             "start_line": 329, "end_line": 400}} for h in harnesses],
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


class CompilerBoundsControls(unittest.TestCase):
    def preservation(self, control="baseline"):
        data = exported(control)
        harness = next(h for h in data["verification_results"]["results"] if h["harness_id"] == PREFIX + ACCEPT)
        metadata = next(h for h in data["harness_metadata"] if h["pretty_name"] == PREFIX + ACCEPT)
        return harness, metadata

    def test_real_export_repeated_bounds_descriptions_are_separate_from_semantic_assertions(self):
        harness, metadata = self.preservation()
        result = validate_harness(harness, metadata)
        self.assertEqual(result["target_assertions"], 9)
        self.assertEqual(result["compiler_bounds"], 4)
        self.assertEqual(result["satisfied_covers"], 1)
        complete = validate(exported(), 0)
        self.assertEqual(complete["target_assertions"], 25)
        self.assertEqual(complete["satisfied_covers"], 15)
        self.assertEqual(complete["compiler_bounds"], {name: 4 if name in {ACCEPT, ACCEPT_TWO} else 0
                                                     for name in ASSERTIONS})

    def test_partial_harness_validation_does_not_relax_complete_run_inventory(self):
        data = exported()
        harness, metadata = self.preservation()
        data["harness_metadata"] = [metadata]
        data["verification_results"]["results"] = [harness]
        data["verification_results"]["summary"].update(total_harnesses=1, executed=1, successful=1)
        with self.assertRaises(ValueError):
            validate(data, 0)

    def test_mutation_line_shifts_preserve_exact_relative_guard_sites(self):
        harness, metadata = self.preservation()
        metadata["source"]["start_line"] += 8
        metadata["source"]["end_line"] += 8
        for check in harness["checks"]:
            if "location" in check:
                check["location"]["line"] = str(int(check["location"]["line"]) + 8)
        self.assertEqual(validate_harness(harness, metadata)["compiler_bounds"], 4)

    def test_failed_unchecked_or_unreachable_bounds_are_rejected(self):
        for status in ("Failure", "Unreachable", "Unknown", "Undetermined", "Satisfied"):
            with self.subTest(status=status):
                harness, metadata = self.preservation()
                harness["checks"][-1]["status"] = status
                with self.assertRaises(ValueError):
                    validate_harness(harness, metadata)

    def test_unknown_bounds_provenance_function_or_description_is_rejected(self):
        for mutate in (
            lambda h, m: h["checks"][-1]["location"].update(file="other.rs"),
            lambda h, m: h["checks"][-1]["location"].update(line="390"),
            lambda h, m: h["checks"][-1]["location"].update(column="65"),
            lambda h, m: h["checks"][-1].update(function="other::function"),
            lambda h, m: h["checks"][-1].update(category="unwind"),
            lambda h, m: h["checks"][-1].update(description="index out of bounds: another compiler check"),
            lambda h, m: m["source"].update(file="other.rs"),
            lambda h, m: m["source"].update(end_line=401),
            lambda h, m: m["source"].update(start_line=True),
        ):
            harness, metadata = self.preservation()
            mutate(harness, metadata)
            with self.assertRaises(ValueError):
                validate_harness(harness, metadata)

    def test_missing_bounds_duplicate_sites_and_duplicate_check_ids_are_rejected(self):
        for mutation in ("missing", "duplicate_site", "duplicate_id"):
            harness, metadata = self.preservation()
            if mutation == "missing":
                harness["checks"].pop()
            elif mutation == "duplicate_site":
                duplicate = copy.deepcopy(harness["checks"][-1])
                duplicate["id"] = 9999
                harness["checks"].append(duplicate)
            else:
                harness["checks"][-1]["id"] = harness["checks"][0]["id"]
            with self.assertRaises(ValueError):
                validate_harness(harness, metadata)

    def test_unknown_or_duplicate_semantic_assertions_are_still_rejected(self):
        for description in ('"new unknown semantic property"', '"factory preserves event type"'):
            harness, metadata = self.preservation()
            harness["checks"].append({"id": 9999, "function": harness["harness_id"], "category": "assertion",
                                      "description": description, "status": "Success"})
            with self.assertRaises(ValueError):
                validate_harness(harness, metadata)

    def test_bounds_failure_cannot_replace_the_intended_payload_mutation(self):
        harness, metadata = self.preservation("factory-payload")
        for check in harness["checks"]:
            if check["status"] == "Failure":
                check["status"] = "Success"
        harness["checks"][-1]["status"] = "Failure"
        with self.assertRaises(ValueError):
            validate_harness(harness, metadata, "factory-payload")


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
