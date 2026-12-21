"""Approval uses the enrolled identity for the exact pending document."""

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import repository_cli as cli


class ApprovalTests(unittest.TestCase):
    def setUp(self):
        self.session = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.repo = Mock(session=self.session, project="sample", commit="revision", profile="checks")
        self.settings = {"trusted": True, "reviewer": "independent", "files": {}}
        for name in ("reviewer.pub", "verifier.pub"):
            data = name.encode()
            (self.session / name).write_bytes(data)
            self.settings["files"][name] = cli.digest(data)
        self.client = Mock()
        self.client.approve.return_value = {"stage": "approved"}
        self.enterContext(patch.object(cli, "locate", return_value=(self.session, self.session)))
        self.enterContext(patch.object(cli.Project, "load", return_value=self.repo))
        self.enterContext(patch.object(cli.service, "client", return_value=self.client))
        self.enterContext(patch.dict(os.environ, SSH_AUTH_SOCK="test-agent"))
        self.sign = self.enterContext(patch.object(cli.subprocess, "run"))
        self.sign.return_value = SimpleNamespace(returncode=0, stdout=b"agent signature")

    def approve(self, role, document, signature=None):
        (self.session / "settings.json").write_bytes(cli.encode(self.settings))
        self.client.status.return_value = {"role": role, "review": document}
        argv = ["trogon", str(self.session), "verify", "approve", cli.digest(document.encode())]
        if signature:
            argv.extend(["--signature", str(signature)])
        with (
            patch.object(sys, "argv", argv),
            patch.object(cli.service, "active", return_value={**self.settings, "port": 9152}),
        ):
            return cli.dispatch(cli.parse())

    def test_signs_exact_bytes_with_the_enrolled_key_for_each_role(self):
        for profile, role in (
            ("checks", "reviewer"),
            ("checks", "verifier"),
            ("scheduler", "design-reviewer"),
            ("scheduler", "code-reviewer"),
            ("scheduler", "release-owner"),
            ("scheduler", "verifier"),
        ):
            with self.subTest(profile=profile, role=role):
                self.repo.profile = profile
                actor = "workflow-verifier" if role == "verifier" else "independent"
                key = "verifier.pub" if role == "verifier" else "reviewer.pub"
                document = json.dumps({"role": role, "actor": actor}, indent=2)
                self.assertEqual(self.approve(role, document)["stage"], "approved")
                self.assertEqual(self.sign.call_args.args[0][-1], self.session / key)
                self.assertEqual(self.sign.call_args.kwargs["input"], document.encode())
                self.client.approve.assert_called_with(document.encode(), b"agent signature")

    def test_submits_detached_signature_without_invoking_the_agent(self):
        detached = self.session / "request.sig"
        detached.write_bytes(b"detached signature")
        document = '{"role":"reviewer","actor":"independent"}\n'
        self.assertEqual(self.approve("reviewer", document, detached)["stage"], "approved")
        self.sign.assert_not_called()
        self.client.approve.assert_called_once_with(document.encode(), b"detached signature")

    def test_refuses_inconsistent_requests_before_signing_or_submitting(self):
        detached = self.session / "request.sig"
        detached.write_bytes(b"detached signature")
        for role, document in (
            ("reviewer", '{"role":"reviewer","actor":"other"}'),
            ("verifier", '{"role":"verifier","actor":"independent"}'),
            ("reviewer", '{"role":"verifier","actor":"workflow-verifier"}'),
            ("reviewer", '{"role":"design-reviewer","actor":"independent"}'),
            ("reviewer", '{"role":"reviewer","actor":"other","actor":"independent"}'),
            ("release-owner", '{"role":"release-owner","actor":"independent"}'),
            ("unknown", '{"role":"unknown","actor":"independent"}'),
        ):
            for signature in (None, detached):
                with self.subTest(document=document, detached=bool(signature)):
                    with self.assertRaises(ValueError):
                        self.approve(role, document, signature)
                    self.sign.assert_not_called()
                    self.client.approve.assert_not_called()

    def test_refuses_untrusted_settings_even_with_matching_files(self):
        self.settings["trusted"] = False
        with self.assertRaises(ValueError):
            self.approve("reviewer", '{"role":"reviewer","actor":"independent"}')
        self.sign.assert_not_called()
        self.client.approve.assert_not_called()

    def test_refuses_a_key_missing_from_enrollment_even_if_present_on_disk(self):
        del self.settings["files"]["reviewer.pub"]
        with self.assertRaises(ValueError):
            self.approve("reviewer", '{"role":"reviewer","actor":"independent"}')
        self.sign.assert_not_called()
        self.client.approve.assert_not_called()
