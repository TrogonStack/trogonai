"""Authoring preserves hypotheses and rejects stale or misattributed approvals."""

import contextlib
import io
import json
import os
import sqlite3
import subprocess
import tempfile
import unittest
from pathlib import Path

from .atlas import entities, inspect, manifest
from .decisions import review
from .interview import main
from .model import HERE, generate, load_profile


def openssl(*args, data=None):
    return subprocess.run(["openssl", *args], input=data, capture_output=True, check=True, timeout=10).stdout


class Authoring(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.folder = Path(self.directory.name)
        self.journal = self.folder / "interview.db"
        self.profile = load_profile()

    def state(self, action=None, signature=None, now=100):
        return review(self.journal, self.profile, now, trust=self.folder, action=action, signature=signature)

    def role(self, name):
        private = openssl("genpkey", "-algorithm", "Ed25519")
        (self.folder / (name + ".pem")).write_bytes(openssl("pkey", "-pubout", data=private))

        def sign(action):
            packet = self.folder / "packet"
            packet.write_bytes(action if isinstance(action, bytes) else self.state(action))
            return openssl("pkeyutl", "-sign", "-inkey", "/dev/stdin", "-rawin", "-in", packet, data=private)

        return sign

    def test_complete_table_matches_the_checked_in_export(self):
        profile = self.profile
        model = generate(profile)
        self.assertEqual(load_profile(HERE / "model.json"), model)
        pairs = {(tuple(s["given"]), s["when"]) for s in model["scenarios"]}
        self.assertEqual(len(pairs), 30)
        self.assertEqual(sum(s["then"] is None for s in model["scenarios"]), 23)
        self.assertIn((("Requested", "TimedOut"), "Authorize"), pairs)
        by_kind = {v["kind"] for v in entities(profile)}
        self.assertTrue(
            {"CommandSlice", "ReadModelSlice", "AutomationSlice", "Storyboard", "EventModel", "Swimlane"}
            <= by_kind
        )
        profile["states"].append("Ghost")
        with self.assertRaisesRegex(ValueError, "Unreachable"):
            generate(profile)

    def test_conflicting_transition_is_not_a_declaration(self):
        self.profile["transitions"].append(["New", "Request", "Captured", "Captured"])
        with self.assertRaisesRegex(ValueError, "Conflicting"):
            generate(self.profile)

    @unittest.skipUnless(os.getenv("VERIFY_NATIVE_ATLAS_INSPECTOR"), "requires pinned Atlas binary")
    def test_owner_manifest_roundtrip(self):
        target = self.folder / "payment.yaml"
        target.write_bytes(manifest(self.profile))
        result = inspect(self.profile, target, os.environ["VERIFY_NATIVE_ATLAS_INSPECTOR"])
        self.assertEqual(result["approval"], "none")
        cases = [
            row
            for e in result["sources"][0]["entities"]
            for row in e.get("commandSlice", {}).get("scenarios", [])
        ]
        self.assertEqual(len(cases), 30)
        target.write_bytes(target.read_bytes().replace(b"REFUSED", b"IGNORED"))
        with self.assertRaisesRegex(ValueError, "Manifest differs"):
            inspect(self.profile, target, os.environ["VERIFY_NATIVE_ATLAS_INSPECTOR"])

    def test_flag_and_draft_survive_restart_without_deciding_policy(self):
        base = ["--journal", str(self.journal), "--profile", str(HERE / "checkout.json")]
        out = self.folder / "result"
        with contextlib.redirect_stdout(io.StringIO()):
            main([*base, "start", "Describe checkout for <test> orders"])
            main(
                [*base, "flag", "pending-timeout", "Try the same provider again?", "--role", "administrator"]
            )
            main([*base, "export", str(out)])
        result = json.loads((out / "review.json").read_bytes())
        self.assertFalse(result["release_authorized"])
        self.assertEqual(result["issues"][-1]["scenarios"], ["pending-timeout"])
        self.assertEqual(result["issues"][-1]["status"], "we don't know")
        self.assertEqual(result["issues"][-1]["role"], "administrator")
        self.assertIn("&lt;test&gt;", (out / "index.html").read_text())
        with self.assertRaisesRegex(ValueError, "duplicate"):
            main(
                [*base, "flag", "pending-timeout", "Try the same provider again?", "--role", "administrator"]
            )
        with self.assertRaisesRegex(ValueError, "Invalid"):
            main([*base, "flag", "no-such-scenario", "What happened?"])

    def test_signed_answer_needs_distinct_reviewer_and_expires(self):
        owner, reviewer = self.role("administrator"), self.role("reviewer")
        answer = {
            "action": "answer",
            "id": "review",
            "answer": "Require manual review",
            "rationale": "Pending risk checks",
            "until": 200,
        }
        approval = {"action": "approve", "id": "review"}
        with self.assertRaisesRegex(ValueError, "current answer"):
            self.state(approval)
        with self.assertRaisesRegex(ValueError, "signature"):
            self.state(answer, reviewer(answer))
        signed = owner(answer)
        self.state(answer, signed)
        with self.assertRaisesRegex(ValueError, "signature"):
            self.state(answer, signed)
        distinct = (self.folder / "reviewer.pem").read_bytes()
        (self.folder / "reviewer.pem").write_bytes((self.folder / "administrator.pem").read_bytes())
        with self.assertRaisesRegex(ValueError, "Independent"):
            self.state(approval, owner(approval))
        (self.folder / "reviewer.pem").write_bytes(distinct)
        self.state(approval, reviewer(approval))

        def status(now):
            return next(item for item in self.state(now=now)["issues"] if item["id"] == "review")["status"]

        self.assertEqual(status(199), "approved locally")
        self.assertEqual(status(200), "expired")
        self.profile["description"] = "Revised interview"
        self.assertEqual(status(101), "we don't know")
        self.profile = load_profile()
        with contextlib.closing(sqlite3.connect(self.journal)) as db, db:
            db.execute("UPDATE history SET signature=x'01' WHERE seq=1")
        with self.assertRaisesRegex(ValueError, "signature"):
            self.state()

    def test_opt_out_requires_current_missing_proof_and_never_waives_policy_or_a_violation(self):
        signer, reviewer = self.role("administrator"), self.role("reviewer")
        scenarios = {row["id"]: "unknown" for row in generate(self.profile)["scenarios"]}
        findings = {"profile": self.state()["profile"], "receipt": "a" * 64, "scenarios": scenarios}
        case = "pending-timeout"
        proposal = {"action": "opt-out", "scenario": case, "rationale": "Synthetic test only", "until": 200}
        approve = {"action": "approve", "id": "opt-out-" + case}

        def apply(action=None, sign=None, now=100):
            kwargs = {"trust": self.folder, "findings": findings, "action": action}
            if sign:
                kwargs["signature"] = sign(review(self.journal, self.profile, now, **kwargs))
            return review(self.journal, self.profile, now, **kwargs)

        with self.assertRaisesRegex(ValueError, "explicitly missing"):
            self.state(proposal)
        for value in ("unknown", "violation", "verified", "evidenced"):
            scenarios[case] = value
            with self.assertRaisesRegex(ValueError, "explicitly missing"):
                apply(proposal)
        scenarios[case] = "missing-proof"
        self.assertEqual(apply(proposal, signer)["issues"][-1]["status"], "pending review")
        scenarios[case] = "violation"
        with self.assertRaisesRegex(ValueError, "current answer"):
            apply(approve)
        scenarios[case] = "missing-proof"
        report = apply(approve, reviewer)
        self.assertEqual(report["issues"][-1]["status"], "opted-out (unproved)")
        self.assertIn(case, report["held"])
        self.assertFalse(report["release_authorized"])
        self.assertEqual(apply(now=200)["issues"][-1]["status"], "expired")
        self.assertEqual(self.state()["issues"][-1]["status"], "recheck required")
        findings["receipt"] = "b" * 64
        self.assertEqual(apply()["issues"][-1]["status"], "recheck required")
        scenarios[case] = "violation"
        self.assertIn(case, apply()["held"])


if __name__ == "__main__":
    unittest.main()
