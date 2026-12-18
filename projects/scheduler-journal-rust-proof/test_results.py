import copy
import unittest

from setup import ASSET
from results import ACCEPT, ASSERTIONS, COVERS, FAILURES, OK, PIN, PREFIX, validate


def exported(control="baseline"):
    harnesses = []
    for name, descriptions in ASSERTIONS.items():
        checks = [{"function": PREFIX + name, "category": "assertion", "description": description,
                   "status": "Failure" if (name, description) in FAILURES[control] else "Success"}
                  for description in sorted(descriptions)]
        checks += [{"function": PREFIX + name, "category": "cover", "description": description, "status": "Satisfied"}
                   for description in sorted(COVERS[name])]
        for index, check in enumerate(checks):
            check["id"] = index
        harnesses.append({"harness_id": PREFIX + name, "checks": checks,
                          "status": "Failure" if any(n == name for n, _ in FAILURES[control]) else "Success"})
    failed = len({n for n, _ in FAILURES[control]})
    return {"metadata": {"kani_version": PIN["kani"], "target": ASSET["target"]}, "tools": {"rustc": PIN["rustc"], "cbmc": PIN["cbmc"]},
            "harness_metadata": [{"pretty_name": h["harness_id"], "attributes": {"kind": "Proof", "should_panic": False},
                                  "is_automatically_generated": False} for h in harnesses],
            "verification_results": {"summary": {"status": "completed", "total_harnesses": 3, "executed": 3,
                                                 "failed": failed, "successful": 3-failed}, "results": harnesses}}


class FalseSuccessControls(unittest.TestCase):
    def test_baseline_and_intended_source_failures_are_distinct(self):
        for control in FAILURES:
            validate(exported(control), 0 if control == "baseline" else 1, control)
        with self.assertRaises(ValueError):
            validate(exported(), 1, "payload")

    def test_wrong_exported_target_cannot_produce_a_receipt_for_the_host(self):
        data = exported()
        data["metadata"]["target"] = "wasm32-unknown-unknown"
        with self.assertRaises(ValueError):
            validate(data, 0)

    def test_zero_exit_without_every_harness_is_rejected(self):
        data = exported()
        data["verification_results"]["results"].pop()
        with self.assertRaises(ValueError):
            validate(data, 0)

    def test_unreachable_missing_and_undetermined_target_assertions_are_rejected(self):
        for status in ("Unreachable", "Undetermined", "Unknown"):
            data = exported()
            data["verification_results"]["results"][0]["checks"][0]["status"] = status
            with self.assertRaises(ValueError):
                validate(data, 0)
        data = exported()
        data["verification_results"]["results"][0]["checks"].pop(0)
        with self.assertRaises(ValueError):
            validate(data, 0)

    def test_safety_or_unwinding_failure_cannot_substitute_for_intended_mutation(self):
        for category in ("unwind", "assertion", "unsupported"):
            data = exported("payload")
            data["verification_results"]["results"][0]["checks"].append(
                {"id": 999, "function": "library", "category": category, "description": "unexpected", "status": "Failure"})
            with self.assertRaises(ValueError):
                validate(data, 1, "payload")

    def test_missing_or_unsatisfied_cover_is_rejected(self):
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
        data["verification_results"]["summary"]["executed"] = 0
        with self.assertRaises(ValueError):
            validate(data, 0)

    def test_mutation_in_another_property_is_rejected(self):
        data = exported("payload")
        checks = next(h for h in data["verification_results"]["results"] if h["harness_id"] == PREFIX + ACCEPT)["checks"]
        next(c for c in checks if c["status"] == "Failure")["description"] = OK
        with self.assertRaises(ValueError):
            validate(data, 1, "payload")


if __name__ == "__main__":
    unittest.main()
