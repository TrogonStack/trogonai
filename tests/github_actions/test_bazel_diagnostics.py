import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / ".config/mise/tasks/github/workflows/ci-bazel/diagnostics"


class BazelDiagnosticsTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.workspace = self.root / "workspace"
        self.runner_temp = self.root / "runner-temp"
        self.output_root = self.root / "bazel"
        self.base = self.output_root / ("a" * 32)
        self.logs = self.base / "execroot/_main/bazel-out/k8-fastbuild/testlogs"
        for path in [self.workspace, self.runner_temp, self.logs]:
            path.mkdir(parents=True)
        (self.logs / "test.log").write_text("fixture log\n")
        (self.workspace / "bazel-testlogs").symlink_to(self.logs, target_is_directory=True)
        self.commands = self.root / "commands.json"
        self.calls = self.root / "calls.jsonl"
        self.config = {"output_base": str(self.base), "bazel-testlogs": str(self.logs)}
        binaries = self.root / "bin"
        binaries.mkdir()
        program = f"""#!{sys.executable}
import json, os
from pathlib import Path
import sys, time
config = json.loads(Path(os.environ["FIXTURE_COMMANDS"]).read_text())
name = Path(sys.argv[0]).name
with Path(os.environ["FIXTURE_CALLS"]).open("a") as calls:
    calls.write(json.dumps([name, *sys.argv[1:]]) + "\\n")
if name == "bazel":
    time.sleep(config.get("bazel_delay", 0))
    for key in ["output_base", "bazel-testlogs"]:
        print(key + ": " + config[key])
elif name == "df":
    print("Filesystem fixture bytes or inodes")
elif name == "du":
    print("17\\t" + sys.argv[-1])
sys.exit(config.get(name + "_exit", 0))
"""
        for name in ["bazel", "df", "du"]:
            executable = binaries / name
            executable.write_text(program)
            executable.chmod(0o755)
        self.environment = {
            **os.environ, "PATH": str(binaries) + os.pathsep + os.environ["PATH"],
            "MISE_PROJECT_ROOT": str(ROOT),
            "GITHUB_WORKSPACE": str(self.workspace), "RUNNER_TEMP": str(self.runner_temp),
            "BAZEL_OUTPUT_USER_ROOT": str(self.output_root),
            "FIXTURE_COMMANDS": str(self.commands), "FIXTURE_CALLS": str(self.calls),
            "UNRELATED_PRIVATE_VALUE": "fixture-only-private-marker",
        }

    def run_task(self):
        self.commands.write_text(json.dumps(self.config))
        result = subprocess.run(
            [str(TASK)], cwd=self.workspace, env=self.environment,
            text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=10, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("fixture-only-private-marker", result.stdout + result.stderr)
        records = [json.loads(line) for line in result.stdout.splitlines()]
        calls = [json.loads(line) for line in self.calls.read_text().splitlines()]
        return records, calls

    def test_reports_real_symlink_and_canonical_paths_without_reading_log_contents(self):
        records, calls = self.run_task()
        alias = next(item for item in records if item.get("label") == "workspace_testlogs")
        canonical = next(item for item in records if item.get("label") == "canonical_testlogs")
        self.assertTrue(alias["symlink"])
        self.assertTrue(alias["exists"])
        self.assertEqual(alias["realpath"], str(self.logs))
        self.assertEqual(canonical["path"], str(self.logs))
        self.assertTrue(canonical["exists"])
        self.assertNotIn("fixture log", json.dumps(records))
        self.assertIn(["bazel", "--noblock_for_lock", "info", "output_base", "bazel-testlogs"], calls)
        self.assertEqual([call[1] for call in calls if call[0] == "df"], ["-B1", "-i"])

    def test_distinguishes_missing_workspace_alias_from_existing_canonical_logs(self):
        (self.workspace / "bazel-testlogs").unlink()
        records, _ = self.run_task()
        self.assertFalse(next(item for item in records if item.get("label") == "workspace_testlogs")["exists"])
        self.assertTrue(next(item for item in records if item.get("label") == "canonical_testlogs")["exists"])

    def test_missing_canonical_logs_are_explicit_and_nonfatal(self):
        (self.logs / "test.log").unlink()
        self.logs.rmdir()
        records, _ = self.run_task()
        self.assertFalse(next(item for item in records if item.get("label") == "canonical_testlogs")["exists"])

    def test_canonical_and_cache_paths_cannot_expand_disk_usage_scope(self):
        escaped = self.root / "outside"
        escaped.mkdir()
        self.config["output_base"] = str(escaped)
        (self.runner_temp / "bazel-disk-cache").symlink_to(escaped, target_is_directory=True)
        records, calls = self.run_task()
        self.assertEqual(
            next(item for item in records if item.get("label") == "bazel_output_base")["status"],
            "outside_scope",
        )
        self.assertEqual(
            next(item for item in records if item.get("label") == "bazel-disk-cache")["status"],
            "outside_scope",
        )
        self.assertNotIn(str(escaped), [call[-1] for call in calls if call[0] == "du"])

    def test_tool_failures_are_data_and_leave_diagnostics_successful(self):
        self.config.update(bazel_exit=2, du_exit=1)
        records, _ = self.run_task()
        self.assertEqual(next(item for item in records if item["kind"] == "bazel_info")["status"], "exit_2")
        self.assertEqual(
            next(item for item in records if item["kind"] == "du" and item["label"] == "repository")["status"],
            "exit_1",
        )

    def test_bazel_lock_or_cleanup_stall_is_bounded_and_nonfatal(self):
        self.config["bazel_delay"] = 6
        started = time.monotonic()
        records, _ = self.run_task()
        self.assertLess(time.monotonic() - started, 8)
        self.assertEqual(next(item for item in records if item["kind"] == "bazel_info")["status"], "timeout")


if __name__ == "__main__":
    unittest.main()
