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
ROOT = HERE.parents[5]


def load_scope():
    loader = importlib.machinery.SourceFileLoader("journal_scope", str(HERE / "scope.py"))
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
            "proto/trogonai/scheduler/schedules/v1/schedule_resumed.proto",
            "projects/scheduler-journal-proof/Properties.lean",
            "projects/scheduler-journal-rust-proof/constructor.rs",
            "projects/scheduler-journal-rust-proof/results.py",
            "projects/scheduler-journal-rust-proof/mutations/payload.patch",
            "projects/scheduler-journal-rust-proof/toolchain.json",
            "projects/scheduler-journal-native-checks/verify.py",
            "projects/scheduler-journal-native-checks/mutations/encode-payload.patch",
            "projects/scheduler-proof/setup.py",
            ".config/mise/tasks/verification/journal-source-proof",
            ".config/mise/config.toml",
            ".github/workflows/ci-bazel.yml",
            ".github/workflows/ci-journal-source-proof.yml",
            ".github/workflows/ci-other.yml",
            "mise.lock",
            ".cargo/config",
            ".cargo/config.toml",
            ".cargo/proof-options.toml",
            ".cargo",
            "projects/.cargo",
            "projects/.cargo/config",
            "projects/.cargo/config.toml",
        ):
            with self.subTest(path=path):
                self.assertTrue(self.scope.needs_proof([path]))

    def test_unrelated_change_does_not_select_proof(self):
        self.assertFalse(self.scope.needs_proof(["docs/product/board.md", "goworkspace/go.sum"]))

    def test_configuration_symlink_targets_outside_selected_prefixes_select_proof(self):
        for kind in ("file", "directory", "home"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                target = root / "build-config.toml"
                target.write_text("[build]\njobs = 4\n")
                home = root / "cargo-home"
                home.mkdir()
                if kind == "directory":
                    directory = root / "build-configuration"
                    directory.mkdir()
                    (directory / "config.toml").write_text(target.read_text())
                    (root / ".cargo").symlink_to(directory, target_is_directory=True)
                else:
                    directory = home if kind == "home" else root / ".cargo"
                    directory.mkdir(exist_ok=True)
                    (directory / "config.toml").symlink_to(target)
                replies = [subprocess.CompletedProcess([], 0, stdout=b""),
                           subprocess.CompletedProcess([], 0, stdout=b"build-config.toml\0")]
                event = {"pull_request": {"base": {"sha": "1" * 40}}}
                with patch.object(self.scope.subprocess, "run", side_effect=replies), \
                     patch.dict(os.environ, {"CARGO_HOME": str(home)}):
                    selected, _ = self.scope.selection("pull_request", event, root)
                self.assertTrue(selected)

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


class RequiredProofResultTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        loader = importlib.machinery.SourceFileLoader(
            "bazel_result", str(ROOT / ".config/mise/lib/bazel_result.py"))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        cls.result = importlib.util.module_from_spec(spec)
        loader.exec_module(cls.result)

    def test_required_result_depends_on_proof_workflow(self):
        workflow = (ROOT / ".github/workflows/ci-bazel.yml").read_text()
        self.assertIn("uses: ./.github/workflows/ci-journal-source-proof.yml", workflow)
        self.assertNotIn("\n  result:\n", workflow)
        continuation = (ROOT / ".github/workflows/ci-bazel-result.yml").read_text()
        self.assertIn("workflows: [CI Bazel]", continuation)

    def test_full_and_fast_results_include_proof_result(self):
        self.assertIn("journal-source-proof", self.result.needed("pull_request", True, False))
        self.assertIn("journal-source-proof", self.result.needed("pull_request", False, False))
        self.assertIn("journal-source-proof", self.result.needed("push", False, False))
        self.assertIn("journal-source-proof", self.result.needed("merge_group", False, False))

    def test_proof_workflow_runs_verification_only_after_selection(self):
        path = ROOT / ".github/workflows/ci-journal-source-proof.yml"
        self.assertTrue(path.is_file(), "required journal proof workflow is missing")
        workflow = path.read_text()
        self.assertIn("workflow_call:", workflow)
        self.assertIn("contents: read", workflow)
        self.assertIn("runs-on: ubuntu-latest", workflow)
        self.assertIn("steps.scope.outputs.run == 'true'", workflow)
        self.assertNotIn("secrets: inherit", workflow)

    def test_native_codec_checks_are_selected_and_uploaded_separately(self):
        workflow = (ROOT / ".github/workflows/ci-journal-source-proof.yml").read_text()
        self.assertIn("mise run --skip-tools github:workflows:ci-journal-source-proof:native-check", workflow)
        self.assertIn("name: journal-native-checks-${{ github.run_attempt }}", workflow)
        self.assertIn("path: projects/scheduler-journal-native-checks/.evidence/native-tests.json", workflow)
        native_upload = workflow.split("name: journal-native-checks-${{ github.run_attempt }}", 1)[1]
        self.assertIn("include-hidden-files: true", native_upload)
        self.assertIn("if-no-files-found: error", native_upload)
        self.assertNotIn("continue-on-error: true", workflow)
        self.assertNotIn("factory.json", workflow)

    def fast_jobs(self, proof):
        return [
            {"name": "Bazel PR validation", "conclusion": "success"},
            {"name": "dylint", "conclusion": "success"},
            {"name": "journal-source-proof / Journal source proof", "conclusion": proof},
            {"name": "sandbox-ratchets", "conclusion": "success"},
        ]

    def test_result_rejects_a_failed_cancelled_or_skipped_proof(self):
        binding = {"event": "pull_request", "fast": True, "fork": False, "conclusion": "success"}
        for status in ("failure", "cancelled", "skipped"):
            with self.subTest(status=status):
                passed, _ = self.result.evaluate(binding, self.fast_jobs(status), set())
                self.assertFalse(passed)

    def test_result_accepts_successful_proof(self):
        binding = {"event": "pull_request", "fast": True, "fork": False, "conclusion": "success"}
        passed, _ = self.result.evaluate(binding, self.fast_jobs("success"), set())
        self.assertTrue(passed)


if __name__ == "__main__":
    unittest.main()
