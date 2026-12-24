"""Operator boundaries at the signed release dashboard."""

import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import release


class SignedDashboardTests(unittest.TestCase):
    def test_shared_account_requires_tls_and_separate_file_inputs(self):
        with tempfile.TemporaryDirectory() as root:
            directory = Path(root)
            both = {"NATS_URL": "tls://broker:4222,tls://peer:4222"}
            for name in ("NATS_CREDS", "NATS_CA"):
                (directory / name).touch()
                both[name] = str(directory / name)
            self.assertEqual(release.shared_account(dict(both, EXTRA="unused")), both)
            for override in ({"NATS_TLS_DISABLED": "true"}, {"NATS_URL": "tls://user@broker:4222"},
                             {"NATS_URL": "nats://broker:4222"}, {"NATS_URL": "tls://broker:4222,nats://peer:4222"},
                             {"NATS_CREDS": ""}, {"NATS_CA": "relative"}, {"NATS_URL": ""}):
                with self.subTest(override=override), self.assertRaises(SystemExit):
                    release.shared_account({**both, **override})

    def test_operators_cannot_continue_from_a_replaced_project_or_refusal(self):
        view = {
            "mode": "operator", "project": "scheduler", "incarnation": "one",
            "busy": False, "withdrawn": [], "lifecycle": [{"held": False}],
            "position": 3, "progress": {"position": 3}, "receipts": [{"refusal": ""}],
        }
        self.assertTrue(release.available(view, "scheduler", "one"))
        for change in [
            {"project": "other"}, {"mode": "rehearsal"}, {"mode": "observe"},
            {"incarnation": "other"}, {"busy": True}, {"withdrawn": ["design"]},
            {"progress": None}, {"position": 4}, {"lifecycle": [{"held": True}]},
            {"receipts": []}, {"receipts": [{"refusal": "stale"}]},
        ]:
            self.assertFalse(release.available({**view, **change}, "scheduler", "one"))

    def test_request_is_preserved_until_a_detached_signature_arrives(self):
        with tempfile.TemporaryDirectory() as folder, patch("release.run") as submit:
            session = Path(folder)
            (session / "reviews").mkdir()
            document = {"head": 9, "command": {"id": "wf-source-check"},
                        "role": "verifier", "actor": "workflow-verifier"}
            step = {"role": "verifier", "reviewer": "workflow-verifier",
                    "review": json.dumps(document, indent=2)}
            args = (session, step, {}, ["cli"])
            self.assertFalse(release.signed_review(*args))
            request = session / "reviews/wf-source-check-9.json"
            self.assertEqual(request.read_text(), step["review"])
            signature = request.with_suffix(".json.sig")
            signature.write_text("test input for the mocked CLI")
            request.write_text(step["review"] + "\n")
            with self.assertRaises(SystemExit):
                release.signed_review(*args)
            request.write_text(step["review"])
            with self.assertRaises(SystemExit):
                release.signed_review(session, dict(step, role="reviewer"), {}, ["cli"])
            submit.assert_not_called()
            self.assertTrue(release.signed_review(*args))
            submit.assert_called_once_with(
                ["cli", "submit-review", "verifier", request, signature], env={}, timeout=45
            )

    def test_untrusted_issuer_stops_before_starting_services(self):
        with tempfile.TemporaryDirectory() as folder, patch("release.run", return_value=b"different"):
            session = Path(folder)
            (session / "issuer.sha256").write_text("0" * 64)
            with self.assertRaisesRegex(SystemExit, "issuer differs"):
                release.validate_trust(session)
