"""Only the exact file exported for the live checks release can be confirmed."""

import json
import tempfile
import unittest
from copy import deepcopy
from pathlib import Path
from types import SimpleNamespace

from repository_project import encode
from repository_receipt import compare
from repository_service import Repository


class ReceiptTests(unittest.TestCase):
    def setUp(self):
        self.path = Path(self.enterContext(tempfile.TemporaryDirectory())) / "receipt.json"
        self.repo = SimpleNamespace(
            profile="checks",
            commit="a" * 40,
            tree="b" * 40,
            project="sample-" + "a" * 40,
            config="c" * 64,
            checks=[{"id": "removal"}, {"id": "journal"}],
        )
        self.report = {
            "schema": 1,
            "commit": self.repo.commit,
            "tree": self.repo.tree,
            "config": self.repo.config,
            "checks": [{"id": "removal", "digest": "d" * 64}, {"id": "journal", "digest": "e" * 64}],
        }
        self.repo.report = lambda: self.report
        self.guarantees = {"removal": "1" * 64, "journal": "2" * 64}
        claims = {key: {"publication": value, "reusable": True} for key, value in self.guarantees.items()}
        view = {
            "head": 41,
            "position": 25,
            "incarnation": "first",
            "policy": "f" * 64,
            "withdrawn": [],
            "proof": {"claims": claims},
        }
        instance = SimpleNamespace(
            repo=self.repo,
            service={"trusted": True},
            submit=lambda: {"stage": "complete", "head": 41},
            view=lambda: view,
        )
        self.live = Repository.release(instance)
        self.raw = encode(self.live) + b"\n"
        self.path.write_bytes(self.raw)

    def test_current_file_returns_only_the_verified_summary(self):
        self.assertEqual(
            compare(self.repo, self.path, self.live),
            {
                "stage": "verified",
                "commit": self.repo.commit,
                "position": 25,
                "head": 41,
                "guarantees": self.guarantees,
            },
        )
        self.assertEqual(self.path.read_bytes(), self.raw)

    def test_rejects_noncanonical_duplicate_or_coerced_values(self):
        for data in (
            self.raw[:-1],
            self.raw + b"\n",
            self.raw[:-1] + b"\r\n",
            b" " + self.raw,
            json.dumps(self.live).encode() + b"\n",
            self.raw.replace(b'"head":41', b'"head":41,"head":41'),
            self.raw.replace(b'"schema":1', b'"schema":1,"schema":1'),
            self.raw.replace(b'"schema":1', b'"schema":true'),
            self.raw.replace(b'"position":25', b'"position":25.0'),
            b"{}\n",
            b"\xff",
        ):
            with self.subTest(data=data[:30]), self.assertRaisesRegex(ValueError, "Receipt differs"):
                self.path.write_bytes(data)
                compare(self.repo, self.path, self.live)

    def test_rejects_substitutions_and_a_superseded_export(self):
        for change in (
            {"head": 42},
            {"position": 26},
            {"incarnation": "replacement"},
            {"policy": "3" * 64},
            {"guarantees": dict(self.guarantees, removal="4" * 64)},
            {"guarantees": {"removal": self.guarantees["removal"]}},
            {"report": dict(self.report, config="5" * 64)},
            {"commit": "6" * 40},
            {"tree": "7" * 40},
            {"project": "other"},
            {"release_file": "unexpected"},
        ):
            with self.subTest(field=list(change)), self.assertRaises(ValueError):
                compare(self.repo, self.path, {**self.live, **change})
        changed = deepcopy(self.live)
        changed["report"]["checks"][0]["digest"] = "8" * 64
        self.path.write_bytes(encode(changed) + b"\n")
        with self.assertRaisesRegex(ValueError, "Receipt differs"):
            compare(self.repo, self.path, self.live)

    def test_even_identical_files_require_complete_live_claims_and_checks(self):
        for change in (
            {"stage": "submitted"},
            {"scope": "local-qualification"},
            {"project": "other"},
            {"head": True},
            {"position": 0},
            {"position": 42},
            {"policy": ""},
            {"incarnation": None},
            {"report": dict(self.report, schema=True)},
            {"report": dict(self.report, checks=self.report["checks"][:1])},
            {"guarantees": {"journal": self.guarantees["journal"]}},
            {"guarantees": dict(self.guarantees, journal=None)},
            {"guarantees": dict(self.guarantees, additional="9" * 64)},
        ):
            live = {**self.live, **change}
            self.path.write_bytes(encode(live) + b"\n")
            with self.subTest(field=list(change)), self.assertRaises(ValueError):
                compare(self.repo, self.path, live)

    def test_requires_an_existing_regular_file_and_checks_profile(self):
        link = self.path.with_suffix(".link")
        link.symlink_to(self.path)
        for path in (link, self.path.parent, self.path.with_suffix(".missing")):
            with self.subTest(path=path.name), self.assertRaises(ValueError):
                compare(self.repo, path, self.live)
        self.repo.profile = "scheduler"
        with self.assertRaisesRegex(ValueError, "checks profile"):
            compare(self.repo, self.path, self.live)
