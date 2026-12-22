"""Only the exact file exported for the live checks release can be confirmed."""

import json
import tempfile
import unittest
from contextlib import redirect_stdout
from copy import deepcopy
from io import StringIO
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import repository_checks
import repository_project as project
import repository_requirements
from repository_project import encode
from repository_receipt import compare, export, show_trace
from repository_service import Repository
from test_repository_project import RepositoryCase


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


class ReceiptTraceTests(RepositoryCase):
    def setUp(self):
        super().setUp()
        project.initialize(self.root, "sample", "checks", "lean", requirements=True)
        manifest = self.root / repository_requirements.MANIFEST
        rules = json.loads(manifest.read_bytes())
        rules["requirements"][1].update(checks=[], obligations=[])
        manifest.write_bytes(encode(rules))
        self.commit()
        self.repo = self.load()
        spec = self.repo.checks[0]
        result = (
            spec["theorems"],
            [spec["control"]],
            {"toolchain": repository_checks.ev.TOOLCHAIN, "refuted": spec["theorems"][0]},
        )
        with patch.object(repository_checks, "_lean", return_value=result):
            report = self.repo.collect(project.private(project.private(self.repo.session) / "submission"))
        self.live = {
            "stage": "complete",
            "scope": "published-guarantees",
            "project": self.repo.project,
            "commit": self.repo.commit,
            "tree": self.repo.tree,
            "position": 25,
            "head": 41,
            "incarnation": "first",
            "policy": "f" * 64,
            "guarantees": {"removal": "1" * 64},
            "report": report,
        }
        self.path = self.home / "receipt.json"
        self.path.write_bytes(export(self.live))

    def test_trace_limits_publication_to_linked_check_and_omits_manifest_prose(self):
        result = compare(self.repo, self.path, self.live, requirements=True)
        trace = result.pop("trace")
        self.assertEqual(result, compare(self.repo, self.path, self.live))
        self.assertEqual(trace["source"], "submit")
        self.assertEqual(trace["guarantee"], "unproved")
        self.assertEqual(trace["source_correspondence"], "unproved")
        self.assertFalse(trace["mathematical_verification"])
        linked, unlinked = trace["requirements"]
        self.assertEqual(linked["status"], "unproved")
        self.assertEqual(unlinked["status"], "unproved")
        self.assertEqual(unlinked["checks"], [])
        self.assertIn("missing-checks", unlinked["gaps"])
        digest = self.live["report"]["checks"][0]["digest"]
        self.assertEqual(
            linked["checks"],
            [{"id": "removal", "method": "lean", "digest": digest, "publication": "1" * 64}],
        )
        self.assertEqual(
            trace["manifest"]["sha256"], project.digest((self.root / repository_requirements.MANIFEST).read_bytes())
        )
        output = StringIO()
        with redirect_stdout(output):
            show_trace(trace)
        for expected in (trace["manifest"]["sha256"], digest, "1" * 64, "unproved", "missing-checks"):
            self.assertIn(expected, output.getvalue())
        for private in ("given", "unknowns", "implementation should", self.repo.checks[0]["objective"]):
            self.assertNotIn(private, json.dumps(trace) + output.getvalue())
        self.assertEqual(self.path.read_bytes(), export(self.live))

    def test_confirmation_requires_the_manifest_only_when_requested(self):
        (self.root / repository_requirements.MANIFEST).unlink()
        self.assertNotIn("trace", compare(self.repo, self.path, self.live))
        with self.assertRaisesRegex(ValueError, "Commit or set aside"):
            compare(self.repo, self.path, self.live, requirements=True)

    def test_invalid_receipt_stops_before_trace_lookup(self):
        self.path.write_bytes(b"{}")
        with patch.object(repository_requirements, "describe") as describe:
            with self.assertRaisesRegex(ValueError, "Receipt differs"):
                compare(self.repo, self.path, self.live, requirements=True)
            describe.assert_not_called()

    def test_trace_refuses_different_source_revision_or_retained_evidence(self):
        original = repository_requirements.describe(self.repo, None, submission=True)
        for change in (
            {"source": "check"},
            {"project": "other"},
            {"commit": "0" * 40},
            {"tree": "0" * 40},
            {"config": "0" * 64},
        ):
            with (
                self.subTest(change=change),
                patch.object(repository_requirements, "describe", return_value={**original, **change}),
                self.assertRaisesRegex(ValueError, "submission"),
            ):
                compare(self.repo, self.path, self.live, requirements=True)
        for change in (
            {"status": "not-run"},
            {"id": "absent"},
            {"method": "tlc"},
            {"digest": "0" * 64},
            {"controls": []},
            {"inventory": []},
        ):
            changed = deepcopy(original)
            changed["requirements"][0]["checks"][0].update(change)
            with (
                self.subTest(change=change),
                patch.object(repository_requirements, "describe", return_value=changed),
                self.assertRaisesRegex(ValueError, "check"),
            ):
                compare(self.repo, self.path, self.live, requirements=True)
