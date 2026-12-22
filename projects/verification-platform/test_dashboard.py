import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import dashboard
import rehearsal


class RehearsalTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.session = Path(temp.name)
        self.args = SimpleNamespace(
            atlas=None, providers=True, report_archive=[], port=9148
        )

    def view(self, stage="complete"):
        return {
            "project": dashboard.PROJECT,
            "incarnation": "original",
            "mode": "rehearsal",
            "progress": {"stage": stage, "position": 8},
            "position": 8,
            "withdrawn": [],
            "lifecycle": [{"held": False}],
            "target": {"phase": "routed"},
            "receipts": [
                {
                    "event": "DeploymentCompleted"
                    if stage == "complete"
                    else "ImplementationRequested",
                    "refusal": "",
                }
            ],
        }

    def test_cannot_advance_a_different_or_held_release(self):
        for change in [
            {"position": 9},
            {"mode": "operator"},
            {"project": "other"},
            {"progress": None},
            {"busy": True},
            {"lifecycle": [{"held": True}]},
            {"withdrawn": ["proof"]},
            {"target": {"phase": "contained"}},
            {"route_expired": True},
            {"receipts": [{"event": "DeploymentCompleted", "refusal": "no"}]},
        ]:
            self.assertFalse(
                rehearsal.permitted(
                    {**self.view(), **change}, "complete", dashboard.PROJECT
                )
            )

    def test_crash_after_dispatch_never_creates_replacement_schedules(self):
        def start():
            return rehearsal.Adapters(
                self.args, self.session, dashboard.PROJECT, self.session / "products"
            )

        with (
            patch("rehearsal.request", return_value=self.view()),
            patch("subprocess.run", side_effect=TimeoutError) as run,
        ):
            start().reconcile("a different journal")
            run.assert_not_called()
            with self.assertRaises(TimeoutError):
                start().reconcile("original")
            start().reconcile("original")
            self.assertEqual(run.call_count, 1)

    def test_board_requires_the_committed_implementation_request(self):
        self.args.atlas = self.session / "atlas"
        self.args.providers = False
        with (
            patch("rehearsal.products", return_value={"complete": False}) as invoke,
            patch("rehearsal.request") as read,
        ):
            adapters = rehearsal.Adapters(
                self.args, self.session, dashboard.PROJECT, self.session / "products"
            )
            read.return_value = self.view("design-review")
            adapters.reconcile("original")
            self.assertEqual(invoke.call_count, 1)
            read.return_value = self.view("implementation")
            adapters.reconcile("original")
            adapters.reconcile("original")
            self.assertEqual(invoke.call_count, 2)
            self.assertEqual(invoke.call_args.args[0], "run")
            self.assertEqual(read.call_args_list[2].args[1]["progress"]["stage"], "implementation")

    def test_missing_or_replaced_journal_storage_cannot_initialize(self):
        (self.session / "journal.json").write_text(json.dumps({"incarnation": "old"}))
        packets = self.session / "products"
        packets.mkdir()
        (packets / "atlas.json").write_text("{}")
        with patch("subprocess.Popen") as launch:
            with self.assertRaisesRegex(SystemExit, "Original journal"):
                dashboard.launch(self.args, self.session)
            (self.session / "journal.json").rename(self.session / "lost.json")
            (self.session / "data").mkdir()
            with self.assertRaisesRegex(SystemExit, "Missing journal pin"):
                dashboard.launch(self.args, self.session)
            launch.assert_not_called()

    def test_only_current_receipts_seed_the_session(self):
        rows = [
            {"producer": "scheduler-journal", "receipt": "design", "status": "current"},
            {"producer": "scheduler-proof", "receipt": "source", "status": "stale"},
        ]
        with patch("diagnostics.report", return_value={"producers": rows}):
            with self.assertRaisesRegex(SystemExit, "scheduler-proof"):
                dashboard.receipts(self.session)
            rows[1]["status"] = "current"
            self.assertEqual(
                dashboard.receipts(self.session),
                {"design": "design", "source": "source"},
            )

    def test_broker_rejects_external_address(self):
        proc = SimpleNamespace(pid=10, poll=lambda: None)
        (self.session / "nats-server_10.ports").write_text(
            json.dumps({"nats": ["nats://example.invalid:4222"]})
        )
        with self.assertRaisesRegex(SystemExit, "loopback"):
            dashboard.broker_url(proc, self.session)
