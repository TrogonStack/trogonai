"""An interrupted proof may leave a complete receipt before its release pointer."""

import json
import os
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, call, patch

import release


class SourceRecovery(unittest.TestCase):
    def setUp(self):
        self.session = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.receipt = self.session / "source.receipt"
        self.checkout = self.session / "candidate"
        self.checkout.mkdir()
        self.store = self.session / "candidate-evidence"
        self.store.mkdir()
        self.packet = {"revision": "1" * 40, "candidate_digest": "2" * 64}
        self.key = "a" * 64
        self.git = self.enterContext(patch.object(release, "git", return_value=self.packet["revision"]))
        self.inspect = self.enterContext(patch.object(release, "run"))
        self.checked = {
            "receipt": self.key,
            "producer": "scheduler-proof",
            "changed": [],
            "commit": "3" * 40,
            "inputs": {release.RESUME: self.packet["candidate_digest"]},
        }
        self.inspect.return_value = json.dumps(self.checked).encode()
        self.newest = self.enterContext(patch.object(release.diagnostics, "newest"))
        self.newest.return_value = ({"scheduler-proof": (1, self.key)}, False)

    def restart(self, *, request="c" * 64, position=8, stage="source-proof", event="ImplementationRequested"):
        view = {
            "mode": "operator", "project": "scheduler", "incarnation": "one",
            "busy": False, "withdrawn": [], "lifecycle": [], "position": 8,
            "progress": {"position": 8, "stage": stage, "request_ref": "c" * 64},
            "receipts": [{"event": event, "refusal": ""}],
        }
        current = {**view, "position": position, "progress": {**view["progress"], "position": position}}
        packet = {**self.packet, "project": "scheduler", "provider": "harness", "complete": True,
                  "request_ref": request, "local": True, "rehearsal": False}
        self.inspect.side_effect = [json.dumps(packet).encode(), json.dumps(self.checked).encode()]
        args = SimpleNamespace(release_dir=self.session, port=9152, project="scheduler", providers=False,
                               model_file=self.session / "model.gguf")
        child = Mock()
        child.poll.side_effect = [None, 0]
        with patch.object(release.time, "sleep"), patch.object(
            release.dashboard, "request", side_effect=[view, current, True]
        ) as dashboard, self.assertRaises(SystemExit):
            release.operate(args, {}, [], "one", [child])
        return dashboard, view

    def test_restart_with_completed_submission_recovers_proof_before_resuming(self):
        dashboard, view = self.restart()
        self.assertEqual(self.inspect.call_count, 2)
        products, proof = (entry.args[0] for entry in self.inspect.call_args_list)
        self.assertEqual(products[2:4], [release.ADAPTER / "products.py", "inspect"])
        options = dict(zip(products[4::2], products[5::2], strict=True))
        self.assertEqual(options["--state"], self.session / "products")
        self.assertEqual(options["--project"], view["project"])
        self.assertEqual(options["--request"], view["progress"]["request_ref"])
        self.assertEqual(proof[2:4], [release.ADAPTER / "build.py", "inspect"])
        self.assertEqual(self.receipt.read_text(), self.key)
        dashboard.assert_called_with(9152, view)

    def test_implementation_still_runs_the_approved_assignment(self):
        dashboard, view = self.restart(stage="implementation")
        products = self.inspect.call_args_list[0].args[0]
        self.assertEqual(products[2:4], [release.ADAPTER / "products.py", "run"])
        self.assertEqual(products[-2:], ["--model-file", self.session / "model.gguf"])
        self.assertEqual(self.receipt.read_text(), self.key)
        dashboard.assert_called_with(9152, view)

    def test_restart_does_not_recreate_a_missing_candidate(self):
        self.checkout.rmdir()
        dashboard, _ = self.restart()
        self.git.assert_called_once_with("rev-parse", "HEAD")
        self.inspect.assert_called_once()
        self.assertEqual(self.inspect.call_args.args[0][2:4], [release.ADAPTER / "products.py", "inspect"])
        self.assertFalse(self.checkout.exists())
        self.assertFalse(self.receipt.exists())
        self.assertEqual(dashboard.call_args_list, [call(9152), call(9152)])

    def test_restart_rejects_a_different_assignment_or_changed_journal(self):
        for change in ({"request": "d" * 64}, {"position": 9}):
            with self.subTest(change=change):
                self.inspect.reset_mock()
                dashboard, _ = self.restart(**change)
                self.inspect.assert_called_once()
                self.assertFalse(self.receipt.exists())
                self.assertTrue(all(entry == call(9152) for entry in dashboard.call_args_list))

    def test_restart_never_recovers_from_a_later_stage_or_receipt(self):
        for change in ({"stage": "complete"}, {"event": "SourceAccepted"}):
            with self.subTest(change=change):
                dashboard, _ = self.restart(**change)
                self.inspect.assert_not_called()
                self.assertFalse(self.receipt.exists())
                dashboard.assert_called_once_with(9152)

    def test_recover_only_the_validated_receipt_without_rerunning_harness_or_proof(self):
        release.prove(self.session, self.packet)
        self.inspect.assert_called_once()
        argv = self.inspect.call_args.args[0]
        self.assertEqual(argv[2:4], [release.ADAPTER / "build.py", "inspect"])
        self.assertEqual(dict(zip(argv[4::2], argv[5::2], strict=True)), {
            "--checkout": self.checkout,
            "--evidence": self.store,
            "--products": self.session / "products",
            "--revision": self.packet["revision"],
            "--candidate-digest": self.packet["candidate_digest"],
            "--source": self.key,
        })
        self.assertEqual(self.receipt.read_text(), self.key)
        self.assertEqual(self.receipt.stat().st_mode & 0o077, 0)
        self.git.assert_called_once_with("rev-parse", "HEAD")

    def test_partial_collection_and_broken_checkout_cannot_start_another_build(self):
        for missing in (({}, False), ({"scheduler-proof": (1, self.key)}, True)):
            self.newest.return_value = missing
            with self.assertRaises(SystemExit):
                release.prove(self.session, self.packet)
        original = self.checkout.rename(self.session / "saved")
        self.checkout.symlink_to(original)
        with self.assertRaises(SystemExit):
            release.prove(self.session, self.packet)
        self.inspect.assert_not_called()
        self.assertFalse(self.receipt.exists())

    def test_mismatched_validation_and_replaced_receipts_cannot_be_published(self):
        for invalid in ({"changed": ["source"]}, {"producer": "journal-lean"}, {"receipt": "b" * 64},
                        {"inputs": {release.RESUME: "f" * 64}}):
            self.inspect.return_value = json.dumps({**self.checked, **invalid}).encode()
            with self.assertRaises(SystemExit):
                release.prove(self.session, self.packet)
            self.assertFalse(self.receipt.exists())
        self.inspect.return_value = json.dumps(self.checked).encode()
        self.newest.side_effect = [self.newest.return_value, ({"scheduler-proof": (2, "b" * 64)}, False)]
        with self.assertRaises(SystemExit):
            release.prove(self.session, self.packet)
        self.assertFalse(self.receipt.exists())

    def test_publication_is_atomic_and_does_not_replace_an_existing_pin(self):
        with patch.object(os, "fsync", side_effect=OSError("interrupted")), self.assertRaises(OSError):
            release.record(self.receipt, b"partial")
        self.assertFalse(self.receipt.exists())
        release.record(self.receipt, b"original")
        with self.assertRaises(FileExistsError):
            release.record(self.receipt, b"replacement")
        self.assertEqual(self.receipt.read_bytes(), b"original")
