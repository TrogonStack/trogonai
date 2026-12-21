import sys
import unittest
from pathlib import Path
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / ".config/mise/lib"))
from proto_approval import LABEL, approved


def event(action, login):
    return {"event": action, "actor": {"login": login}, "label": {"name": LABEL}}


class ProtoApprovalTests(unittest.TestCase):
    def setUp(self):
        self.pr = {"number": 42, "labels": [{"name": LABEL}]}

    def test_missing_or_breaking_exemption_never_approves(self):
        for labels in (
            [],
            [{"name": "buf:skip:breaking"}],
            [{"name": "buf skip breaking"}],
        ):
            get = Mock()
            self.assertFalse(approved({"labels": labels}, get))
            get.assert_not_called()

    def test_only_maintain_and_admin_can_approve(self):
        for role in ("admin", "maintain", "write", "triage", "read", "none"):
            with self.subTest(role=role):
                get = Mock(
                    side_effect=[[event("labeled", "reviewer")], {"role_name": role}]
                )
                self.assertEqual(approved(self.pr, get), role in ("admin", "maintain"))
                get.assert_called_with("collaborators/reviewer/permission")

    def test_reapplication_checks_the_latest_actor_across_pages(self):
        first = [event("labeled", "maintainer")] + [{"event": "commented"}] * 99
        last = [event("unlabeled", "maintainer"), event("labeled", "contributor")]
        get = Mock(side_effect=[first, last, {"role_name": "write"}])
        self.assertFalse(approved(self.pr, get))
        self.assertEqual(
            get.call_args_list[1].args[0], "issues/42/events?per_page=100&page=2"
        )
        get.assert_called_with("collaborators/contributor/permission")

    def test_stale_payload_or_missing_history_does_not_approve(self):
        for events in ([], [event("labeled", "owner"), event("unlabeled", "owner")]):
            self.assertFalse(approved(self.pr, Mock(return_value=events)))

    def test_api_failure_stops_the_check(self):
        with self.assertRaises(TimeoutError):
            approved(self.pr, Mock(side_effect=TimeoutError))
