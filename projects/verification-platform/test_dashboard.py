import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import dashboard


class DashboardTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.session = Path(temp.name)

    def test_reconciliation_only_submits_resume_for_the_observed_project(self):
        view = {
            "project": "scheduler",
            "incarnation": "original",
            "progress": {"stage": "source-review", "role": "reviewer"},
            "position": 8,
        }
        with patch("dashboard.HTTPConnection") as connect:
            client = connect.return_value
            client.getresponse.return_value.status = 204
            self.assertTrue(dashboard.request(9152, view))
            method, route, payload, headers = client.request.call_args.args
            self.assertEqual((method, route), ("POST", "/api/action"))
            self.assertEqual(headers["Origin"], "http://127.0.0.1:9152")
            self.assertEqual(
                json.loads(payload),
                {
                    "intent": "resume",
                    "project": "scheduler",
                    "incarnation": "original",
                    "stage": "source-review",
                    "position": 8,
                },
            )
            client.getresponse.return_value.status = 409
            self.assertFalse(dashboard.request(9152, view))
            self.assertEqual(client.close.call_count, 2)

    def test_retired_report_option_stops_before_starting_a_broker(self):
        import subprocess

        result = subprocess.run(
            ["bash", Path(__file__).parent / "integrations/report-live.sh"],
            env={"REPORT_REHEARSAL_PORT": "9148", "PATH": "/usr/bin:/bin"},
            capture_output=True,
            timeout=10,
            check=False,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn(b"REPORT_ROUTE_PORT", result.stderr)

    def test_broker_rejects_external_address(self):
        proc = SimpleNamespace(pid=10, poll=lambda: None)
        (self.session / "nats-server_10.ports").write_text(
            json.dumps({"nats": ["nats://example.invalid:4222"]})
        )
        with self.assertRaisesRegex(SystemExit, "loopback"):
            dashboard.broker_url(proc, self.session)
