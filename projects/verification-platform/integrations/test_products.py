"""Offline receipt checks and an opt-in round trip through the local products."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
try:
    import assignment
    import candidate
    import design
    import products
    from local import ROOT, encode, read, ref, write
finally:
    sys.path.pop(0)


class Receipts(unittest.TestCase):
    def setUp(self):
        state = tempfile.TemporaryDirectory()
        self.addCleanup(state.cleanup)
        self.state = Path(state.name).resolve()

    def test_model_covers_deleted_and_paused(self):
        docs = [json.loads(doc) for doc in design.manifests("scheduler-local").split(b"\n---\n")]
        command = next(doc["spec"] for doc in docs if doc["kind"] == "CommandSlice")
        deleted, paused = command["scenarios"]
        self.assertEqual(deleted["given"][:-1], paused["given"])
        self.assertEqual(deleted["given"][-1]["event"]["id"]["slug"], "schedule.removed")
        self.assertEqual(deleted["reject"]["reasonCode"], "SCHEDULE_DELETED")
        self.assertEqual(deleted["reject"]["doc"], "DecisionError::Terminal { state, reason: ScheduleTerminalReason::Removed }")
        self.assertEqual(paused["emit"]["events"][0]["event"]["id"]["slug"], "schedule.resumed")

    def test_rehearsal_requires_both_the_decision_and_the_admission_guard(self):
        seen = []
        approved = candidate.SOURCE.read_bytes()
        original = candidate.STATE.read_bytes()

        def prepare(workspace):
            for path, data in ((candidate.DECIDE, approved), (candidate.EVOLVE, original),
                               (candidate.DECIDE.with_suffix("") / "tests.rs", candidate.TESTS.read_bytes())):
                (workspace / path).parent.mkdir(parents=True, exist_ok=True)
                (workspace / path).write_bytes(data)

        def run(workspace, variant):
            seen.append((variant, (workspace / candidate.DECIDE).read_bytes() == approved,
                         (workspace / candidate.EVOLVE).read_bytes() == original))
            return {}

        with (patch.object(candidate, "prepare", prepare), patch.object(candidate, "regression", run),
              patch.object(candidate, "harness", return_value=(approved, {}))):
            candidate.execute(self.state, "launch", lambda: None)
        self.assertEqual(seen, [("acceptDeleted", False, False), ("admitDeleted", True, False),
                                ("restored", True, True)])
        write(self.state / "controls.json", {"acceptDeleted": {}, "restored": {}})
        with self.assertRaisesRegex(ValueError, "missing control"):
            candidate.inspect(self.state, "launch", {})

    def test_stage_order_and_scope(self):
        with self.assertRaises(ValueError):
            products.load(self.state, "scheduler-local")
        self.assertEqual(list(self.state.iterdir()), [])
        journal = products.load(self.state, "scheduler-local", initialize=True)
        with self.assertRaises(ValueError):
            products.load(self.state, "another")
        with self.assertRaises(ValueError):
            products.inspect(self.state, journal, "design")
        with self.assertRaises(ValueError):
            products.inspect(self.state, journal)
        journal["stages"] = ["claim"]
        write(self.state / products.MANIFEST, journal)
        with self.assertRaises(ValueError):
            products.load(self.state)

    def test_reject_nonempty_or_shared_state(self):
        (self.state / "unrelated").write_text("existing")
        with self.assertRaises(ValueError):
            products.load(self.state, "scheduler-local", initialize=True)
        self.state.chmod(0o755)
        with self.assertRaises(ValueError), products.locked(self.state, True):
            self.fail("unexpected lock")

    def test_exclusive_writer(self):
        with (products.locked(self.state, True), self.assertRaises(BlockingIOError),
              products.locked(self.state, True)):
            self.fail("two writers")

    def test_named_control_failures_only(self):
        outcomes = {candidate.REMOVED: "FAILED", candidate.REPLAYED: "FAILED", candidate.PAUSED: "ok"}
        candidate.check_results(outcomes, True)
        with self.assertRaises(ValueError):
            candidate.check_results(outcomes, False)
        for bad in ({}, {**outcomes, candidate.PAUSED: "FAILED"}, {**outcomes, "unrelated": "FAILED"}):
            with self.assertRaises(ValueError):
                candidate.check_results(bad, True)

    def test_claim_and_completion_are_bound_to_epoch_and_task(self):
        scope = {"project": "scheduler-local"}
        task = "thr-" + "0" * 26
        issue = {"id": task, "title": design.TITLE, "body": assignment.brief(scope),
                 "channel": "agents", "createdAtMs": "100"}
        link = {"threadId": task, "revision": "2"}
        claim = {"threadId": task, "revision": "3", "lease": {"holder": "operator",
                 "epoch": "1", "expiresAtMs": "200"}}
        for name, value in (("issue", issue), ("link", link), ("claim", claim)):
            write(self.state / f"{name}.json", value)
        record = assignment.inspect(self.state, scope)
        completion = {"receipt": {"revision": "4", "threadId": task},
                      "thread": {"threadId": task, "task": {"state": "completed"},
                                 "messages": [{"author": "operator", "content": {"markdown": encode(record).decode()}}]}}
        write(self.state / "completion.json", completion)
        self.assertEqual(assignment.confirm(self.state, record, record), ref(completion))
        with self.assertRaises(ValueError):
            assignment.confirm(self.state, record, {**record, "epoch": 2})
        write(self.state / "link.json", {**link, "threadId": "another"})
        with self.assertRaises(ValueError):
            assignment.inspect(self.state, scope)

    @unittest.skipUnless(os.environ.get("VERIFY_LOCAL_PRODUCTS") == "1", "requires local product binaries")
    def test_local_products(self):
        project = "rehearsal-roundtrip"

        def invoke(*args, succeeds=True):
            result = subprocess.run([sys.executable, "-B", HERE / "products.py", *args,
                                     "--state", self.state, "--project", project], cwd=ROOT, capture_output=True, check=False,
                                    timeout=1500)
            self.assertEqual(result.returncode, 0 if succeeds else 1, result.stderr.decode())
            if succeeds:
                return json.loads(result.stdout)
            self.assertEqual(result.stdout, b"")

        scope = invoke("design", "--atlas", os.environ["ATLAS_CHECKOUT"])
        self.assertFalse(scope["complete"])
        self.assertEqual(invoke("inspect", "--until", "design"), scope)
        invoke("inspect", succeeds=False)
        issue = invoke("issue")
        self.assertEqual(issue["design_ref"], scope["design_ref"])
        packet = invoke("run")
        self.assertEqual(packet["issue_ref"], issue["issue_ref"])
        self.assertEqual(packet["resume_digest"], scope["resume_digest"])
        self.assertTrue(packet["complete"] and packet["local"] and packet["rehearsal"])
        self.assertEqual(packet, invoke("run"))
        self.assertEqual(packet, invoke("inspect"))
        journal = read(self.state / products.MANIFEST)
        journal["stages"] = ["design", "issue", "claim"]
        journal["files"] = products.hashes(self.state, journal["stages"])
        journal["elapsed_ms"] = {key: journal["elapsed_ms"][key] for key in journal["stages"]}
        write(self.state / products.MANIFEST, journal)
        patch = self.state / "change.patch"
        saved = patch.read_bytes()
        patch.write_bytes(b"")
        invoke("run", succeeds=False)
        self.assertEqual(patch.read_bytes(), b"")
        patch.write_bytes(saved)
        resumed = invoke("run")
        for key in ("completion_ref", "claim_ref", "run_ref", "source_ref"):
            self.assertEqual(resumed[key], packet[key])
        for name in ("atlas.json", "candidate.rs", "claim.json", "completion.json", "controls.json"):
            path = self.state / name
            original = path.read_bytes()
            path.write_bytes(original + b"x")
            invoke("inspect", succeeds=False)
            path.write_bytes(original)
        bundle = read(self.state / "atlas.json")
        bundle["signature"]["value"] = "AAAA"
        write(self.state / "atlas.json", bundle)
        journal = read(self.state / products.MANIFEST)
        journal["files"] = products.hashes(self.state, journal["stages"])
        write(self.state / products.MANIFEST, journal)
        invoke("inspect", succeeds=False)
