"""Public-API checks for the live recorder's pre-storage audit."""

import json
import tempfile
import unittest
from pathlib import Path

from provider import RecordingProvider


class RequestPrivacyTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.trace = Path(tmp.name) / "trace.jsonl"
        self.recorder = RecordingProvider(
            case_id="fh.test.audit",
            model="fixture",
            script=[{"type": "message", "text": "ok"}],
            log_path=self.trace,
            audit=True,
            audit_markers=("fixture-canary",),
        )

    def assert_blocked(self, raw, path="/v1/responses"):
        self.recorder.reset()
        status, _, reply = self.recorder.handle("POST", path, raw)
        self.assertEqual(status, 400)
        self.assertNotIn(b"canary", reply)
        self.assertEqual(self.recorder.audit_counts(), {"checked": 1, "blocked": 1})
        self.assertEqual(self.trace.read_bytes(), b"")

    def test_nested_key_value_or_encoded_argument_stops_before_recording(self):
        domain = "example.invalid"
        for value in (
            {"FIXTURE-Canary": "ok"},
            {"input": [{"output": "fixture-canary"}]},
            {"arguments": r'{"arg":"fixture-\u0063anary"}'},
            {"output": r'{"api_key":"canary"}'},
            {"input": [{"token": "canary"}]},
            {"authorization": "canary"},
            {"clientSecret": "canary"},
            {"content": f"from sample@{domain}"},
            {"content": "/home/operator/canary"},
            {"content": r"C:\Users\example\canary"},
            {"content": "<environment_context>"},
            {"content": "fh.test.audit"},
            {"expected_behavior": "canary"},
            {"path": "/bench/cases/fixtures/other"},
        ):
            with self.subTest(keys=list(value)):
                self.assert_blocked(json.dumps(value).encode())
        self.assert_blocked(rb'{"input":"fixture-\u0063anary"}')

    def test_invalid_payloads_and_unapproved_routes_are_never_recorded(self):
        for raw in (
            b"not json",
            b"[]",
            b'{"input":"discarded","input":"ok"}',
            b'{"input": NaN}',
            b'{"input": 1e999}',
            b'{"input":"\xff"}',
        ):
            with self.subTest(length=len(raw)):
                self.assert_blocked(raw)
        self.assert_blocked(b"{}", "/v1/responses?fixture-canary")
        self.assert_blocked(b"{}", "/unexpected")

    def test_retry_latches_until_reset_and_cache_identifiers_are_allowed(self):
        self.assert_blocked(b'{"input":"fixture-canary"}')
        status, _, _ = self.recorder.handle("POST", "/responses", b"{}")
        self.assertEqual(status, 400)
        self.assertEqual(self.recorder.audit_counts(), {"checked": 2, "blocked": 2})
        self.assertEqual(self.trace.read_bytes(), b"")
        self.recorder.reset()
        status, _, _ = self.recorder.handle("GET", "/v1/models", b"")
        self.assertEqual(status, 200)
        self.assertEqual(self.recorder.audit_counts(), {"checked": 0, "blocked": 0})
        body = {
            "prompt_cache_key": "a" * 32,
            "input": "/tmp/run/tree/home/file task-execution-set",
        }
        status, _, _ = self.recorder.handle(
            "POST", "/responses", json.dumps(body).encode()
        )
        self.assertEqual(status, 200)
        self.assertEqual(self.recorder.audit_counts(), {"checked": 1, "blocked": 0})
        self.assertEqual(self.recorder.events()[0]["payload"]["body"], body)
