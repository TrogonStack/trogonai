"""Reject unrelated review requests before starting any proof tool."""

import json
from unittest.mock import patch

from repository_project import Project, digest
from repository_recheck import recheck
from test_repository_project import RepositoryCase


class RecheckTest(RepositoryCase):
    def setUp(self):
        super().setUp()
        self.repo = self.example()
        self.path = self.home / "request.json"
        self.command = {
            "project": self.repo.project,
            "id": "repo-support-removal",
            "cause": "support",
            "correlation": "removal",
            "kind": "check",
            "key": "removal-check",
            "expected_version": 1,
            "pins": [{"generation": "a" * 32}],
            "action": {},
        }
        self.request = {
            "actor": "workflow-verifier",
            "role": "verifier",
            "incarnation": "first",
            "policy": "b" * 64,
            "head": 8,
            "command": self.command,
        }

    def rejected(self, raw, expected=None):
        self.path.write_bytes(raw)
        with patch.object(Project, "collect") as collect, self.assertRaises(ValueError):
            try:
                recheck(self.repo, self.path, expected or digest(raw))
            finally:
                collect.assert_not_called()

    def test_wrong_request_bytes_or_identity(self):
        raw = json.dumps(self.request, indent=2).encode()
        self.rejected(raw, "0" * 64)
        self.rejected(raw + b"\n")
        self.rejected(raw.replace(b'"head": 8', b'"head": 7, "head": 8'))
        self.rejected(b"[" * 4096 + b"]" * 4096)
        for change in (
            {"role": "reviewer"},
            {"actor": "other"},
            {"policy": "short"},
            {"head": True},
            {"head": 0},
            {"incarnation": ""},
            {"extra": False},
        ):
            with self.subTest(change=change):
                self.rejected(json.dumps({**self.request, **change}, indent=2).encode())

    def test_wrong_commit_claim_or_decision(self):
        for change in (
            {"project": "another"},
            {"id": "repo-support-other"},
            {"cause": "publication"},
            {"correlation": "other"},
            {"kind": "claim"},
            {"key": "other-check"},
            {"expected_version": 2},
            {"expected_version": True},
            {"expected_version": 1.0},
            {"extra": False},
            {"pins": []},
            {"pins": self.command["pins"] * 2},
            {"pins": [{"generation": "other"}]},
            {"action": None},
        ):
            with self.subTest(change=change):
                request = dict(self.request, command={**self.command, **change})
                self.rejected(json.dumps(request, indent=2).encode())

    def test_missing_command_identity(self):
        for field in ("id", "key", "expected_version"):
            with self.subTest(field=field):
                command = self.command.copy()
                del command[field]
                self.rejected(json.dumps(dict(self.request, command=command), indent=2).encode())
