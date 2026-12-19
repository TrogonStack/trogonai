"""An interrupted proof may leave a complete receipt before its release pointer."""

import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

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
