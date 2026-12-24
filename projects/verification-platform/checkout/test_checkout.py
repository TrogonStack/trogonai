import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import proof
import scenarios
import verify
from authoring.model import generate, load_profile


class CheckoutChecks(unittest.TestCase):
    def test_fixture_resolves_the_original_decider_manifest(self):
        self.assertEqual(
            verify.source_contract(),
            "rsworkspace/crates/decider/trogon-decider/Cargo.toml",
        )

    def test_every_history_including_late_authorization(self):
        profile = load_profile()
        rows = scenarios.explore(profile)
        self.assertEqual(len(rows), 45)
        self.assertEqual(len({(tuple(r["given"]), r["when"]) for r in rows}), 45)
        self.assertEqual(len({tuple(r["given"]) for r in rows}), 9)

    def test_detect_semantic_contradiction_and_missing_reply(self):
        cases = generate(load_profile())["scenarios"]
        answers = [json.dumps({"event": r["then"], "state": r["state"]}) for r in cases]
        self.assertEqual(scenarios.compare(cases, answers), [])
        answers[0] = '{"event":null,"state":"New"}'
        (problem,) = scenarios.compare(cases, answers)
        self.assertEqual(problem["scenario"]["id"], "new-request")
        with self.assertRaisesRegex(ValueError, "Missing"):
            scenarios.compare(cases, answers[:-1])
        answers[0] = '{"event":null,"event":"Requested","state":"Pending"}'
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            scenarios.compare(cases, answers)

    def test_positive_control_required_even_with_matching_trace(self):
        with (
            TemporaryDirectory() as tmp,
            patch.object(
                verify,
                "run",
                return_value='CHECKOUT_TRACE ["Requested","TimedOut","Authorized","Captured"]',
            ),
            self.assertRaisesRegex(ValueError, "Incomplete"),
        ):
            verify.live_transport(Path(tmp))

    def test_wrong_temporal_failure_is_not_a_control(self):
        with (
            TemporaryDirectory() as tmp,
            patch.object(
                verify,
                "run",
                return_value="ok    tlaworkspace/checkout-payment/Guarded.cfg: violation LegalStream",
            ),
            self.assertRaisesRegex(ValueError, "Missing TLC"),
        ):
            verify.temporal(Path(tmp))

    def test_no_placeholder_axioms(self):
        with TemporaryDirectory() as tmp, patch.object(proof.subprocess, "run") as lean:
            lean.return_value.returncode = 0
            lean.return_value.stderr = ""
            lean.return_value.stdout = "'decisionRefines' depends on axioms: [sorryAx]"
            with self.assertRaisesRegex(ValueError, "unsupported proof axiom"):
                proof.check_lean(Path(tmp) / "Unknown.lean", ["decisionRefines"])
