import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


TASK = (
    Path(__file__).resolve().parents[2]
    / ".config/mise/tasks/github/workflows/container-artifacts/publish-charts"
)
COMMIT = "c" * 40
VERSION = "0.0.0-sha-" + COMMIT
REGISTRY = "registry.example/charts"
TAG_NOT_FOUND = (
    'Error: failed to perform "Tag" on destination: sha256:'
    + "d" * 64
    + ": not found"
)

FAKE_HELM = r'''
import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
with open(os.environ["CALLS"], "a") as calls:
    calls.write(json.dumps(["helm"] + args) + "\n")

if args[0] == "package":
    directory = Path(args[1])
    destination = Path(args[args.index("--destination") + 1])
    (destination / (directory.name + ".tgz")).write_text(directory.name)
elif args[:2] == ["show", "chart"]:
    print("name: " + Path(args[2]).read_text())
elif args[0] == "push":
    state = Path(os.environ["STATE"]) / "push-count"
    count = int(state.read_text()) + 1 if state.exists() else 1
    state.write_text(str(count))
    failures = os.environ["PUSH_FAILURES"].split(",") if os.environ["PUSH_FAILURES"] else []
    if count <= len(failures):
        print(failures[count - 1], file=sys.stderr)
        sys.exit(1)
    print("Pushed: " + Path(args[1]).name)
'''

FAKE_ORAS = r'''
import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
with open(os.environ["CALLS"], "a") as calls:
    calls.write(json.dumps(["oras"] + args) + "\n")

reference = args[-1]
if "--descriptor" in args:
    print("Error: " + reference + ": not found", file=sys.stderr)
    sys.exit(1)
state = Path(os.environ["STATE"]) / "fetch-count"
count = int(state.read_text()) + 1 if state.exists() else 1
state.write_text(str(count))
if count <= int(os.environ["FETCH_NOT_FOUND"]):
    print("Error: " + reference + ": not found", file=sys.stderr)
    sys.exit(1)
print(json.dumps({"annotations": {"org.opencontainers.image.revision": os.environ["REVISION"]}}))
'''

FAKE_YQ = r'''
import sys

args = sys.argv[1:]
if args[0] == "-i":
    sys.exit(0)
expression = args[1]
if expression == ".dependencies | length":
    print(0)
elif expression == 'has("serviceImage")':
    print("false")
elif expression == ".name":
    print(sys.stdin.read().split("name: ", 1)[1].strip())
else:
    raise AssertionError(args)
'''

FAKE_JQ = r'''
import json
import sys

assert sys.argv[1:] == ["-r", '.annotations["org.opencontainers.image.revision"]'], sys.argv
print(json.load(sys.stdin)["annotations"]["org.opencontainers.image.revision"])
'''

FAKE_SLEEP = r'''
import json
import os
import sys

with open(os.environ["CALLS"], "a") as calls:
    calls.write(json.dumps(["sleep"] + sys.argv[1:]) + "\n")
'''


class PublishChartsTests(unittest.TestCase):
    def setUp(self):
        self.temporary_directory = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary_directory.name)
        self.state = self.root / "state"
        self.state.mkdir()
        self.calls = self.root / "calls.jsonl"
        self.commands = self.root / "bin"
        self.commands.mkdir()
        for name, source in {
            "helm": FAKE_HELM,
            "oras": FAKE_ORAS,
            "yq": FAKE_YQ,
            "jq": FAKE_JQ,
            "sleep": FAKE_SLEEP,
        }.items():
            command = self.commands / name
            command.write_text(f"#!{sys.executable}\n{source}")
            command.chmod(0o755)
        self.project = self.root / "project"
        (self.project / "devops/helm/charts/trogon-sandbox").mkdir(parents=True)
        (self.project / "digests").mkdir()

    def tearDown(self):
        self.temporary_directory.cleanup()

    def publish(self, *, push_failures=(), fetch_not_found=0, revision=COMMIT):
        env = dict(os.environ)
        env.update(
            PATH=str(self.commands) + os.pathsep + env["PATH"],
            CALLS=str(self.calls),
            STATE=str(self.state),
            PUSH_FAILURES=",".join(push_failures),
            FETCH_NOT_FOUND=str(fetch_not_found),
            REVISION=revision,
            MISE_PROJECT_ROOT=str(self.project),
            CHART_REGISTRY=REGISTRY,
            COMMIT=COMMIT,
            DIGEST_DIR=str(self.project / "digests"),
            GITHUB_ACTOR="example",
            GITHUB_TOKEN="non-secret-test-fixture",
            SOURCE_URL="https://github.com/example/project",
        )
        return subprocess.run(
            ["bash", str(TASK)],
            cwd=self.project,
            env=env,
            text=True,
            capture_output=True,
            check=False,
        )

    def calls_to(self, command, *prefix):
        calls = [json.loads(line) for line in self.calls.read_text().splitlines()]
        return [
            call[1:]
            for call in calls
            if call[0] == command and call[1 : 1 + len(prefix)] == list(prefix)
        ]

    def test_push_succeeds_without_retry(self):
        result = self.publish()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.calls_to("helm", "push")), 1)
        self.assertEqual(self.calls_to("sleep"), [])

    def test_tag_not_found_is_retried_with_backoff_until_the_push_succeeds(self):
        result = self.publish(push_failures=(TAG_NOT_FOUND, TAG_NOT_FOUND))

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.calls_to("helm", "push")), 3)
        self.assertEqual(self.calls_to("sleep"), [["2"], ["4"]])
        self.assertIn("::warning title=Chart push retried::trogon-sandbox.tgz", result.stdout)
        self.assertIn(TAG_NOT_FOUND, result.stderr)

    def test_tag_not_found_fails_after_the_last_attempt(self):
        result = self.publish(push_failures=(TAG_NOT_FOUND,) * 5)

        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(self.calls_to("helm", "push")), 5)
        self.assertEqual(self.calls_to("sleep"), [["2"], ["4"], ["8"], ["16"]])
        tag_reads = [call for call in self.calls_to("oras", "manifest", "fetch") if "--descriptor" not in call]
        self.assertEqual(tag_reads, [])

    def test_other_push_errors_fail_without_retry(self):
        result = self.publish(push_failures=("Error: unexpected status code 401: unauthorized",))

        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(self.calls_to("helm", "push")), 1)
        self.assertEqual(self.calls_to("sleep"), [])
        self.assertIn("unauthorized", result.stderr)

    def test_a_tag_that_does_not_resolve_yet_is_fetched_again(self):
        result = self.publish(fetch_not_found=2)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls_to("sleep"), [["2"], ["4"]])
        self.assertIn("::warning title=Chart lookup retried::", result.stdout)

    def test_a_tag_that_never_resolves_fails_after_the_last_attempt(self):
        result = self.publish(fetch_not_found=5)

        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.calls_to("sleep"), [["2"], ["4"], ["8"], ["16"]])

    def test_a_published_chart_with_another_revision_still_fails(self):
        result = self.publish(revision="e" * 40)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("expected " + COMMIT, result.stderr)


if __name__ == "__main__":
    unittest.main()
