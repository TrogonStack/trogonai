import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import observe
from compare_runs import expected, request_diagnostics, requests
from test_compare_runs import CASE, capture


class AuditCoverage(unittest.TestCase):
    def test_last_budget_input_is_checked_before_compaction(self):
        with tempfile.TemporaryDirectory() as tmp:
            recorder = observe.make_recorder(
                observe.BUDGET_CASE, "fixture", [observe.BUDGET_CALL] * 1000, Path(tmp)
            )
            for _ in range(999):
                self.assertEqual(recorder.handle("POST", "/responses", b"{}")[0], 200)
            body = {"input": [{"content": [{"text": observe.SYNTHETIC_API_KEY}]}]}
            status, _, _ = recorder.handle(
                "POST", "/responses", json.dumps(body).encode()
            )
            self.assertEqual(status, 400)
            self.assertEqual(recorder.audit_counts(), {"checked": 1000, "blocked": 1})
            self.assertEqual(len(recorder.events()), 1998)
            self.assertNotIn(observe.SYNTHETIC_API_KEY, recorder.log_path.read_text())

    def test_budget_history_requires_the_entire_body_digest_and_input_count(self):
        case = observe.BUDGET_CASE
        row = capture("candidate")
        row.update(expected(case)[0])
        for event in row["events"]:
            event["case_id"] = case
        call = row["events"][0]["payload"]
        for digest, count in (
            (None, 1),
            ("invalid", 1),
            ("a" * 64, True),
            ("a" * 64, -1),
        ):
            call.update(body_sha256=digest, input_count=count)
            with self.assertRaisesRegex(ValueError, "digest"):
                requests(case, row, "candidate")
        call.update(body_sha256="a" * 64, input_count=1)
        calls = requests(case, row, "candidate")
        changed = [dict(call, body_sha256="b" * 64)]
        self.assertEqual(request_diagnostics(calls, changed)["exact_requests"], 0)

    def test_blocked_request_rejects_capture_even_on_normal_exit(self):
        make = observe.make_recorder

        def recorder(*args):
            server = make(*args)
            server.handle("POST", "/responses", b'{"api_key":"synthetic"}')
            return server

        with (
            patch("observe.make_recorder", recorder),
            patch("observe.require_reference_container"),
            patch("observe.execute", return_value=(0, b"", b"", False)),
            self.assertRaisesRegex(ValueError, "audit"),
        ):
            observe.run(CASE)

    def test_comparison_refuses_missing_partial_or_failed_audits(self):
        row = capture("candidate")
        total = len(row["events"]) // 2
        for audit in (
            None,
            {"checked": total - 1, "blocked": 0},
            {"checked": total, "blocked": 1},
        ):
            with self.subTest(audit=audit), self.assertRaisesRegex(ValueError, "audit"):
                requests(CASE, dict(row, audit=audit), "candidate")
