import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


TASKS = (
    Path(__file__).resolve().parents[2]
    / ".config/mise/tasks/github/workflows/canary-container-images"
)
RESOLVE_TASK = TASKS / "resolve-canary-target"
MARK_TASK = TASKS / "mark-canary-published"
MAIN_SHA = "a" * 40
RESOLVED_SHA = "b" * 40
STATUS_JQ = '[.statuses // [] | .[] | select(.context == "canary/published")][0].state // ""'
TARGET_URL = "https://github.com/example/project/actions/runs/123"

FAKE_GH_RESOLVE = r'''
import json
import os
import sys

args = sys.argv[1:]
with open(os.environ["GH_CALLS"], "a") as calls:
    calls.write(json.dumps(args) + "\n")

assert args[0] == "api", args
assert os.environ.get("GITHUB_TOKEN"), "gh did not receive GITHUB_TOKEN"
assert args[args.index("--method") + 1] == "GET", args
if "repos/example/project/commits" in args:
    assert args[args.index("sha=refs/heads/main") - 1] == "--raw-field", args
    assert args[args.index("per_page=1") - 1] == "--field", args
    assert args[args.index("--jq") + 1] == ".[0].sha", args
    if os.environ["TEST_TIP_API_FAILURE"] == "true":
        sys.exit(1)
    print(os.environ["TEST_TIP"])
elif "repos/example/project/commits/" + os.environ["TEST_TIP"] + "/status" in args:
    assert args[args.index("--jq") + 1] == os.environ["TEST_STATUS_JQ"], args
    if os.environ["TEST_STATUS_API_FAILURE"] == "true":
        sys.exit(1)
    rows = [
        line.split("\t", 1)
        for line in os.environ["TEST_STATUS_ROWS"].splitlines()
        if line
    ]
    state = next((state for context, state in rows if context == "canary/published"), "")
    if state:
        print(state)
else:
    raise AssertionError(args)
'''

FAKE_GH_MARK = r'''
import json
import os
import sys

args = sys.argv[1:]
with open(os.environ["GH_CALLS"], "a") as calls:
    calls.write(json.dumps(args) + "\n")

assert args[0] == "api", args
assert os.environ.get("GITHUB_TOKEN"), "gh did not receive GITHUB_TOKEN"
assert args[args.index("--method") + 1] == "POST", args
assert "repos/example/project/statuses/" + os.environ["CANARY_SHA"] in args, args
for field in (
    "state=success",
    "context=canary/published",
    "target_url=" + os.environ["TARGET_URL"],
):
    assert field in args, args
    assert args[args.index(field) - 1] == "--raw-field", args
if os.environ["TEST_GH_FAILURE"] == "true":
    sys.exit(1)
print("{}")
'''


class CanaryTaskTestCase(unittest.TestCase):
    def setUp(self):
        self.temporary_directory = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary_directory.name)
        self.output = self.root / "github-output"
        self.output.touch()
        self.calls = self.root / "gh-calls.jsonl"
        self.commands = self.root / "bin"
        self.commands.mkdir()

    def tearDown(self):
        self.temporary_directory.cleanup()

    def install_fake_gh(self, source):
        gh = self.commands / "gh"
        gh.write_text(f"#!{sys.executable}\n{source}")
        gh.chmod(0o755)

    def task_env(self, **overrides):
        env = dict(os.environ)
        env.update(
            PATH=str(self.commands) + os.pathsep + env["PATH"],
            GH_CALLS=str(self.calls),
            GITHUB_OUTPUT=str(self.output),
            GITHUB_REF="refs/heads/main",
            GITHUB_SHA=MAIN_SHA,
            CANARY_SHA=MAIN_SHA,
            GITHUB_TOKEN="non-secret-test-fixture",
            GITHUB_REPOSITORY="example/project",
            TARGET_URL=TARGET_URL,
        )
        env.update(overrides)
        return env

    def run_task(self, task, env):
        return subprocess.run(
            ["bash", str(task)],
            cwd=self.root,
            env=env,
            text=True,
            capture_output=True,
            check=False,
        )

    def recorded_calls(self):
        if not self.calls.exists():
            return []
        return [json.loads(line) for line in self.calls.read_text().splitlines()]


class ResolveCanaryTargetTests(CanaryTaskTestCase):
    def run_resolve(
        self,
        *,
        ref="refs/heads/main",
        sha=MAIN_SHA,
        tip=RESOLVED_SHA,
        status_rows="",
        tip_api_failure=False,
        status_api_failure=False,
        drop_env=(),
    ):
        self.install_fake_gh(FAKE_GH_RESOLVE)
        self.calls.unlink(missing_ok=True)
        self.output.write_text("")
        env = self.task_env(
            GITHUB_REF=ref,
            GITHUB_SHA=sha,
            TEST_TIP=tip,
            TEST_STATUS_JQ=STATUS_JQ,
            TEST_STATUS_ROWS=status_rows,
            TEST_TIP_API_FAILURE=str(tip_api_failure).lower(),
            TEST_STATUS_API_FAILURE=str(status_api_failure).lower(),
        )
        for name in drop_env:
            env.pop(name, None)
        result = self.run_task(RESOLVE_TASK, env)
        return result, self.output.read_text()

    def test_resolves_main_tip_and_reports_successful_publication(self):
        result, output = self.run_resolve(status_rows="canary/published\tsuccess\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, f"sha={RESOLVED_SHA}\npublished=true\n")

    def test_reports_unpublished_when_no_status_exists(self):
        result, output = self.run_resolve()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, f"sha={RESOLVED_SHA}\npublished=false\n")

    def test_non_success_states_do_not_count_as_published(self):
        for state in ("pending", "failure", "error"):
            with self.subTest(state=state):
                result, output = self.run_resolve(
                    status_rows=f"canary/published\t{state}\n"
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(output, f"sha={RESOLVED_SHA}\npublished=false\n")

    def test_other_contexts_do_not_count_as_published(self):
        result, output = self.run_resolve(
            status_rows="ci/build\tsuccess\ncanary/published-extra\tsuccess\n"
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, f"sha={RESOLVED_SHA}\npublished=false\n")

    def test_newest_status_wins(self):
        result, output = self.run_resolve(
            status_rows=(
                "canary/published\tpending\n"
                "canary/published\tsuccess\n"
            )
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, f"sha={RESOLVED_SHA}\npublished=false\n")

        result, output = self.run_resolve(
            status_rows=(
                "canary/published\tsuccess\n"
                "canary/published\tpending\n"
            )
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, f"sha={RESOLVED_SHA}\npublished=true\n")

    def test_status_is_queried_for_the_resolved_tip(self):
        result, output = self.run_resolve(
            sha=MAIN_SHA,
            tip=RESOLVED_SHA,
            status_rows="canary/published\tsuccess\n",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, f"sha={RESOLVED_SHA}\npublished=true\n")
        self.assertIn(
            f"repos/example/project/commits/{RESOLVED_SHA}/status",
            self.recorded_calls()[1],
        )

    def test_non_main_ref_is_rejected_before_github_is_called(self):
        for ref in ("refs/heads/feature", "refs/tags/main", "refs/heads/main-2", "main"):
            with self.subTest(ref=ref):
                result, output = self.run_resolve(ref=ref)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(output, "")
                self.assertEqual(self.recorded_calls(), [])

    def test_missing_required_environment_fails_before_github_is_called(self):
        for name in (
            "GITHUB_OUTPUT",
            "GITHUB_REF",
            "GITHUB_TOKEN",
            "GITHUB_REPOSITORY",
        ):
            with self.subTest(name=name):
                result, output = self.run_resolve(drop_env=(name,))
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(output, "")
                self.assertEqual(self.recorded_calls(), [])

    def test_tip_api_failure_writes_no_outputs(self):
        result, output = self.run_resolve(tip_api_failure=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(output, "")
        self.assertEqual(len(self.recorded_calls()), 1)

    def test_status_api_failure_writes_no_outputs(self):
        result, output = self.run_resolve(status_api_failure=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(output, "")
        self.assertEqual(len(self.recorded_calls()), 2)

    def test_malformed_tip_writes_no_outputs(self):
        for tip in ("", "null", "not-a-sha", "a" * 39, "a" * 41, "A" * 40, "g" * 40):
            with self.subTest(tip=tip):
                result, output = self.run_resolve(tip=tip)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(output, "")
                self.assertEqual(len(self.recorded_calls()), 1)


class MarkCanaryPublishedTests(CanaryTaskTestCase):
    def run_mark(
        self,
        *,
        sha=MAIN_SHA,
        run_sha=MAIN_SHA,
        target_url=TARGET_URL,
        gh_failure=False,
        drop_env=(),
    ):
        self.install_fake_gh(FAKE_GH_MARK)
        self.calls.unlink(missing_ok=True)
        env = self.task_env(
            GITHUB_SHA=run_sha,
            CANARY_SHA=sha,
            TARGET_URL=target_url,
            TEST_GH_FAILURE=str(gh_failure).lower(),
        )
        for name in drop_env:
            env.pop(name, None)
        return self.run_task(MARK_TASK, env)

    def test_creates_success_status_for_the_exact_sha(self):
        result = self.run_mark(sha=RESOLVED_SHA, run_sha=MAIN_SHA)
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.recorded_calls()
        self.assertEqual(len(calls), 1)
        args = calls[0]
        self.assertIn(f"repos/example/project/statuses/{RESOLVED_SHA}", args)
        self.assertNotIn(f"repos/example/project/statuses/{MAIN_SHA}", args)
        self.assertIn("state=success", args)
        self.assertIn("context=canary/published", args)
        self.assertIn(f"target_url={TARGET_URL}", args)

    def test_github_output_is_not_required(self):
        result = self.run_mark(drop_env=("GITHUB_OUTPUT",))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_malformed_sha_is_rejected_before_github_is_called(self):
        for sha in ("", "a" * 39, "a" * 41, "A" * 40, "g" * 40, "not-a-sha"):
            with self.subTest(sha=sha):
                result = self.run_mark(sha=sha)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(self.recorded_calls(), [])

    def test_missing_required_environment_fails_before_github_is_called(self):
        for name in (
            "CANARY_SHA",
            "GITHUB_TOKEN",
            "GITHUB_REPOSITORY",
            "TARGET_URL",
        ):
            with self.subTest(name=name):
                result = self.run_mark(drop_env=(name,))
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(self.recorded_calls(), [])

    def test_gh_failure_fails_the_task(self):
        result = self.run_mark(gh_failure=True)
        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
