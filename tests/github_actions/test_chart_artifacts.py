import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


TASKS = (
    Path(__file__).resolve().parents[2]
    / ".config/mise/tasks/github/workflows/container-artifacts"
)
PUBLISH_CHARTS = TASKS / "publish-charts"
CHART_IMAGE_PINS = TASKS / "chart-image-pins"
COMMIT = "a" * 40
DIGEST = "sha256:" + "b" * 64

FAKE_YQ = r'''
import json
import os
import sys

args = sys.argv[1:]
with open(os.environ["TASK_TEST_LOG"], "a") as log:
    log.write(json.dumps({
        "tool": "yq",
        "args": args,
        "VERSION": os.environ.get("VERSION"),
        "CHART_IMAGE_TAG": os.environ.get("CHART_IMAGE_TAG"),
        "COMMIT": os.environ.get("COMMIT"),
    }) + "\n")

if not args:
    sys.exit(1)
if args[0] == "-i":
    sys.exit(0)
if args[0] != "eval":
    sys.exit(1)
expression = args[1]
answers = {
    'has("serviceImage")': "true",
    ".dependencies | length": "0",
    ".name": "trogon-sandbox",
}
if expression not in answers:
    raise SystemExit("unexpected yq expression: " + expression)
if args[-1] == "-":
    sys.stdin.read()
print(answers[expression])
'''

FAKE_HELM = r'''
import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
with open(os.environ["TASK_TEST_LOG"], "a") as log:
    log.write(json.dumps({
        "tool": "helm",
        "args": args,
        "VERSION": os.environ.get("VERSION"),
        "CHART_IMAGE_TAG": os.environ.get("CHART_IMAGE_TAG"),
    }) + "\n")

if not args:
    sys.exit(1)
command = args[0]
if command == "registry":
    sys.stdin.read()
elif command == "package":
    destination = Path(args[args.index("--destination") + 1])
    (destination / ("trogon-sandbox-" + os.environ["VERSION"] + ".tgz")).touch()
elif command == "show":
    print("name: trogon-sandbox")
elif command in {"dependency", "push"}:
    pass
else:
    raise SystemExit("unexpected helm command: " + command)
'''

FAKE_ORAS = r'''
import json
import os
import sys

args = sys.argv[1:]
with open(os.environ["TASK_TEST_LOG"], "a") as log:
    log.write(json.dumps({"tool": "oras", "args": args}) + "\n")

if args[:2] == ["manifest", "fetch"] and "--descriptor" in args:
    sys.exit(1)
if args[:2] == ["manifest", "fetch"]:
    print("{}")
elif args[:1] == ["resolve"]:
    print(os.environ["TEST_DIGEST"])
else:
    raise SystemExit("unexpected oras command: " + " ".join(args))
'''

FAKE_JQ = r'''
import os
import sys

sys.stdin.read()
print(os.environ["COMMIT"])
'''


class ChartArtifactTaskTests(unittest.TestCase):
    def setUp(self):
        self.temporary_directory = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary_directory.name)
        self.commands = self.root / "bin"
        self.commands.mkdir()
        self.log = self.root / "calls.jsonl"
        self.log.touch()
        self.chart = self.root / "devops/helm/charts/trogon-sandbox"
        self.chart.mkdir(parents=True)
        (self.chart / "Chart.yaml").write_text("name: trogon-sandbox\n")
        (self.chart / "values.yaml").write_text("serviceImage: {}\n")
        self.digests = self.root / "digests"
        self.digests.mkdir()
        (self.digests / "trogon-sandbox").write_text(DIGEST + "\n")
        self.install_fake("yq", FAKE_YQ)
        self.install_fake("helm", FAKE_HELM)
        self.install_fake("oras", FAKE_ORAS)
        self.install_fake("jq", FAKE_JQ)

    def tearDown(self):
        self.temporary_directory.cleanup()

    def install_fake(self, name, source):
        command = self.commands / name
        command.write_text(f"#!{sys.executable}\n{source}")
        command.chmod(0o755)

    def task_env(self, **overrides):
        env = dict(os.environ)
        env.update(
            PATH=str(self.commands) + os.pathsep + env["PATH"],
            MISE_PROJECT_ROOT=str(self.root),
            TASK_TEST_LOG=str(self.log),
            COMMIT=COMMIT,
            DIGEST_DIR=str(self.digests),
            GITHUB_ACTOR="test-actor",
            GITHUB_TOKEN="non-secret-test-fixture",
            SOURCE_URL="https://github.com/example/project",
            TEST_DIGEST=DIGEST,
        )
        env.update(overrides)
        return env

    def run_task(self, task, **overrides):
        return subprocess.run(
            ["bash", str(task)],
            cwd=self.root,
            env=self.task_env(**overrides),
            text=True,
            capture_output=True,
            check=False,
        )

    def calls(self, tool):
        return [
            json.loads(line)
            for line in self.log.read_text().splitlines()
            if json.loads(line)["tool"] == tool
        ]

    def test_publish_charts_defaults_to_the_commit_version_and_image_tag(self):
        result = self.run_task(PUBLISH_CHARTS)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"== stamp 0.0.0-sha-{COMMIT}", result.stdout)
        yq_calls = self.calls("yq")
        self.assertTrue(
            any(
                call["VERSION"] == f"0.0.0-sha-{COMMIT}"
                and call["CHART_IMAGE_TAG"] == COMMIT
                for call in yq_calls
            )
        )
        expressions = "\n".join(
            " ".join(call["args"]) for call in yq_calls if call["args"][0] == "-i"
        )
        self.assertIn(".serviceImage.tag = strenv(CHART_IMAGE_TAG)", expressions)
        self.assertIn(".appVersion = strenv(CHART_IMAGE_TAG)", expressions)
        self.assertIn(
            '.annotations["org.opencontainers.image.revision"] = strenv(COMMIT)',
            expressions,
        )

    def test_publish_charts_accepts_preview_version_and_image_tag(self):
        version = f"0.0.0-pr-7-{COMMIT}"
        image_tag = f"pr-7-{COMMIT}"
        result = self.run_task(
            PUBLISH_CHARTS,
            CHART_VERSION=version,
            CHART_IMAGE_TAG=image_tag,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"== stamp {version}", result.stdout)
        self.assertTrue(
            any(
                call["VERSION"] == version and call["CHART_IMAGE_TAG"] == image_tag
                for call in self.calls("yq")
            )
        )

    def test_chart_image_pins_defaults_to_the_commit_tag(self):
        result = self.run_task(CHART_IMAGE_PINS, DIGEST_DIR="")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"tag: {COMMIT}", result.stdout)
        self.assertIn(
            f"ghcr.io/trogonstack/images/trogonai/trogon-sandbox:{COMMIT}",
            self.calls("oras")[0]["args"],
        )

    def test_chart_image_pins_accepts_a_preview_image_tag(self):
        image_tag = f"pr-7-{COMMIT}"
        result = self.run_task(
            CHART_IMAGE_PINS,
            CHART_IMAGE_TAG=image_tag,
            DIGEST_DIR="",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"tag: {image_tag}", result.stdout)
        self.assertIn(
            f"ghcr.io/trogonstack/images/trogonai/trogon-sandbox:{image_tag}",
            self.calls("oras")[0]["args"],
        )


if __name__ == "__main__":
    unittest.main()
