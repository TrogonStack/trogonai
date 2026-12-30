"""Protect the Board assignment when the offline Harness stops mid-launch."""

import subprocess
import sys
import tempfile
import unittest
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import repository_service as service

sys.path.insert(0, str(Path(__file__).resolve().parent / "integrations"))
try:
    import implementation
    import products
    from harness_failure import OUTPUTS, REPORT, Phase, interrupted
    from local import Rejected, digest, encode, write
finally:
    sys.path.pop(0)


class Recovery(unittest.TestCase):
    def setUp(self):
        home = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.repo = SimpleNamespace(profile="scheduler", session=home)
        self.state = home / "products"
        self.state.mkdir(mode=0o700)
        self.marker = self.state / "launch.json"
        self.report = self.state / REPORT
        self.launch = "resume-" + "1" * 64
        self.base = b"#[derive(Debug, Clone)]\npub struct ResumeSchedule {\n    pub id: ScheduleId,\n}\n"
        source = home / "input.rs"
        source.write_bytes(self.base)
        self.source = {
            "request": {"profile": {}, "task": implementation.DERIVE_TASK},
            "resume_digest": digest(self.base),
        }
        self.enterContext(patch.object(implementation.candidate, "SOURCE", source))

    def execute(self, authorize=None):
        implementation.execute(
            self.state,
            self.launch,
            authorize or (lambda: write(self.marker, self.launch)),
            self.source,
            self.state,
        )

    def check_failure(self, phase):
        with self.assertRaisesRegex(Rejected, phase.value):
            self.execute()
        self.assertEqual(self.report.read_bytes(), encode(phase.record(self.launch)))
        self.assertEqual(self.report.stat().st_mode & 0o077, 0)
        message = service.stopped_message(self.repo)
        self.assertIn(phase.value, message)
        self.assertIn("Do not replay", message)
        self.assertTrue(interrupted(self.state))

    def test_refused_lease_does_not_claim_harness_started(self):
        with self.assertRaisesRegex(Rejected, "lease"):
            self.execute(Mock(side_effect=Rejected("lease")))
        self.assertFalse(interrupted(self.state))
        self.assertFalse(self.report.exists())

    def test_startup_timeout_invalid_response_and_missing_edit_are_distinct(self):
        process = Mock()
        process.poll.return_value = None
        with (
            patch.object(implementation, "port", return_value=1234),
            patch.object(implementation, "server_binary", return_value=self.state),
            patch.object(implementation, "service", return_value=nullcontext(process)),
            patch.object(implementation, "wait_for_model") as ready,
            patch.object(implementation, "run") as ask,
        ):
            ready.side_effect = OSError("untrusted details")
            self.check_failure(Phase.STARTUP)
            ready.side_effect = None
            ask.side_effect = subprocess.TimeoutExpired(["private arguments"], 260, output=b"child output")
            self.check_failure(Phase.TIMEOUT)
            ask.side_effect = Rejected("untrusted details")
            self.check_failure(Phase.INFERENCE)
            ask.side_effect = None
            ask.return_value = b"unrecognized response"
            self.check_failure(Phase.RESPONSE)
            ask.return_value = encode(
                {"tool_calls": [], "exit_code": 0, "model": implementation.MODEL, "session_id": "unused"}
            )
            self.check_failure(Phase.EDIT)
        self.assertFalse((self.state / "candidate.rs").exists())

    def test_post_edit_failures_dont_release_unchecked_candidates(self):
        output = self.base.replace(b"Clone", b"Clone, PartialEq, Eq")
        with (
            patch.object(implementation, "harness", return_value=(self.base, {})) as harness,
            patch.object(implementation, "profile", return_value={"changed": True}) as profile,
            patch.object(implementation.candidate, "prepare", side_effect=OSError()) as prepare,
        ):
            self.check_failure(Phase.PROFILE)
            profile.return_value = {}
            self.check_failure(Phase.SCOPE)
            prepare.assert_not_called()
            harness.return_value = (output, {})
            self.check_failure(Phase.WORKSPACE)
            self.assertFalse((self.state / "candidate.rs").exists())
            with (
                patch.object(implementation, "regress", return_value={}),
                patch.object(implementation.candidate, "patch", side_effect=OSError()),
            ):
                self.check_failure(Phase.SAVE)
                self.assertTrue((self.state / "candidate.rs").is_file())

    def test_comparison_contract_matches_the_compiled_oracle(self):
        self.assertIn("PartialEq", implementation.DERIVE_TASK)
        self.assertIn("Eq", implementation.DERIVE_TASK.split())
        with (
            patch.object(implementation, "profile", return_value={}),
            patch.object(implementation.candidate, "prepare") as prepare,
        ):
            for traits in (b"PartialEq", b"Eq", b"Hash"):
                edit = self.base.replace(b"Clone", b"Clone, " + traits)
                with patch.object(implementation, "harness", return_value=(edit, {})):
                    self.check_failure(Phase.SCOPE)
            prepare.assert_not_called()

    def test_reviewed_briefs_retain_the_exact_approved_task(self):
        profile = dict.fromkeys(("model_digest", "server", "harness", "edit_tool", "read_tool"), "a" * 64)
        profile.update(
            provider=implementation.PROVIDER, model=implementation.MODEL, contract=implementation.derive_contract()
        )

        def scope(task):
            return implementation.scope("project", "design", {"request": {"profile": profile, "task": task}})

        before, after = scope(implementation.ORIGINAL_TASK), scope(implementation.DERIVE_TASK)
        self.assertEqual(before["task"], implementation.ORIGINAL_TASK)
        self.assertNotEqual(before["base_ref"], after["base_ref"])
        with self.assertRaises(Rejected):
            scope(implementation.DERIVE_TASK + " Remove tests.")
        with self.assertRaises(Rejected):
            scope(implementation.TASK)
        profile["contract"] = implementation.contract()
        with self.assertRaises(Rejected):
            scope(implementation.TASK)
        with self.assertRaises(Rejected):
            scope(implementation.DERIVE_TASK)

    def test_formatting_and_test_failures_are_distinct(self):
        output = self.base.replace(b"Clone", b"Clone, PartialEq, Eq")
        self.source["test_digest"] = digest(b"test source")

        def prepare(workspace):
            implementation_file = workspace / implementation.candidate.DECIDE
            tests = implementation_file.with_suffix("") / "tests.rs"
            tests.parent.mkdir(parents=True)
            implementation_file.write_bytes(self.base)
            tests.write_bytes(b"test source")

        with (
            patch.object(implementation, "harness", return_value=(output, {})),
            patch.object(implementation, "profile", return_value={}),
            patch.object(implementation.candidate, "prepare", side_effect=prepare),
            patch.object(implementation, "run", side_effect=Rejected("private diff")) as formatter,
            patch.object(implementation.candidate, "regression", side_effect=Rejected("private tests")) as tests,
        ):
            self.check_failure(Phase.FORMAT)
            tests.assert_not_called()
            formatter.side_effect = None
            self.check_failure(Phase.TESTS)
            tests.assert_called_once()
            self.assertFalse((self.state / "candidate.rs").exists())

    def test_unwritable_diagnostic_does_not_erase_launch_or_leak_details(self):
        with (
            patch.object(implementation, "harness", side_effect=OSError("untrusted details")),
            patch.object(implementation, "write", side_effect=OSError()),
            self.assertRaisesRegex(Rejected, Phase.STARTUP.value),
        ):
            self.execute()
        self.assertFalse(self.report.exists())
        self.assertTrue(self.marker.is_file())
        self.assertIn("no candidate", service.stopped_message(self.repo))

    def test_ignore_malformed_foreign_or_linked_reports(self):
        write(self.marker, self.launch)
        expected = service.stopped_message(self.repo)
        record = Phase.TIMEOUT.record(self.launch)
        for malformed in (
            b"untrusted",
            encode(Phase.TIMEOUT.record("resume-" + "2" * 64)),
            encode(dict(record, phase="untrusted")),
            encode(dict(record, extra="untrusted")),
            encode(dict(record, schema=True)),
            encode(record) + b" " * 256,
        ):
            self.report.write_bytes(malformed)
            self.assertEqual(service.stopped_message(self.repo), expected)
        target = self.report.rename(self.state / "target")
        write(target, record)
        self.report.symlink_to(target)
        self.assertEqual(service.stopped_message(self.repo), expected)

    def test_partial_launch_cannot_restart_board_or_service(self):
        args = SimpleNamespace(project="scheduler", operation="run", atlas=None, request="1" * 64)
        products.load(self.state, args.project, initialize=True)
        write(self.marker, self.launch)
        with (
            patch.object(products, "broker") as broker,
            patch.object(service, "check_service", return_value=None),
            patch.object(service.subprocess, "Popen") as spawn,
        ):
            for name in OUTPUTS:
                with self.assertRaisesRegex(Rejected, "Do not replay"):
                    products.collect(self.state, args)
                with self.assertRaisesRegex(ValueError, "Do not replay"):
                    service.start_service(self.repo, None)
                (self.state / name).write_bytes(b"candidate")
            self.assertFalse(interrupted(self.state))
            (self.state / "controls.json").write_bytes(b"")
            self.assertTrue(interrupted(self.state))
            (self.state / "controls.json").write_bytes(b"controls")
            self.marker.unlink()
            with self.assertRaisesRegex(Rejected, "Do not replay"):
                products.collect(self.state, args)
            broker.assert_not_called()
            spawn.assert_not_called()
