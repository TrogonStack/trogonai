import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


HERE = Path(__file__).resolve().parent


def load_scope():
    loader = importlib.machinery.SourceFileLoader("journal_scope", str(HERE / "scope"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class JournalScopeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.scope = load_scope()

    def test_rust_and_verification_changes_select_proof(self):
        for path in (
            "rsworkspace/crates/scheduler/trogon-scheduler/src/processor/execution/wakeup/durable.rs",
            "rsworkspace/crates/decider/trogon-decider-runtime/src/stream/recover_append.rs",
            "rsworkspace/crates/platform/trogon-nats/src/lib.rs",
            "rsworkspace/Cargo.lock",
            "projects/scheduler-journal-proof/Properties.lean",
            "projects/scheduler-proof/setup.py",
            ".config/mise/tasks/verification/journal-source-proof",
            ".config/mise/config.toml",
            ".github/workflows/ci-bazel.yml",
            ".github/workflows/ci-journal-source-proof.yml",
        ):
            with self.subTest(path=path):
                self.assertTrue(self.scope.needs_proof([path]))

    def test_unrelated_change_does_not_select_proof(self):
        self.assertFalse(self.scope.needs_proof(["docs/product/board.md", "goworkspace/go.sum"]))

    def test_missing_or_invalid_base_selects_proof(self):
        for event in ({}, {"pull_request": {"base": {"sha": "not-a-commit"}}}):
            with self.subTest(event=event):
                selected, _ = self.scope.selection("pull_request", event, HERE)
                self.assertTrue(selected)

    def test_main_and_merge_queue_select_proof(self):
        for event_name in ("push", "merge_group", "workflow_dispatch"):
            with self.subTest(event_name=event_name):
                selected, _ = self.scope.selection(event_name, {}, HERE)
                self.assertTrue(selected)

    def test_git_failure_selects_proof(self):
        event = {"pull_request": {"base": {"sha": "1" * 40}}}
        with patch.object(self.scope.subprocess, "run", side_effect=OSError("git unavailable")):
            selected, _ = self.scope.selection("pull_request", event, HERE)
        self.assertTrue(selected)

    def test_deleted_and_renamed_inputs_select_proof(self):
        event = {"pull_request": {"base": {"sha": "1" * 40}}}
        replies = [
            subprocess.CompletedProcess([], 0, stdout=b""),
            subprocess.CompletedProcess([], 0, stdout=b"rsworkspace/removed.rs\0docs/moved.md\0"),
        ]
        with patch.object(self.scope.subprocess, "run", side_effect=replies) as run:
            selected, _ = self.scope.selection("pull_request", event, HERE)
        self.assertTrue(selected)
        self.assertIn("--no-renames", run.call_args.args[0])

    def test_cli_writes_selected_result(self):
        with tempfile.TemporaryDirectory() as temporary:
            event = Path(temporary) / "event.json"
            output = Path(temporary) / "output"
            event.write_text(json.dumps({}))
            environment = {"GITHUB_EVENT_NAME": "merge_group", "GITHUB_EVENT_PATH": str(event),
                           "GITHUB_OUTPUT": str(output)}
            with patch.dict(os.environ, environment, clear=False):
                self.scope.main()
            self.assertEqual(output.read_text(), "run=true\n")


if __name__ == "__main__":
    unittest.main()
