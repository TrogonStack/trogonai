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
IMAGE_PUBLISHED = TASKS / "image-published"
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
        "DIGEST": os.environ.get("DIGEST"),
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

FAKE_DOCKER = r'''
import os
import sys

lookup = os.environ.get("TEST_IMAGE_LOOKUP", "missing")
if lookup == "existing":
    print(os.environ["TEST_DIGEST"])
else:
    errors = {
        "missing": f"ERROR: {sys.argv[-1]}: not found",
        "denied": "ERROR: failed to fetch token: 403 Forbidden: denied",
    }
    print(errors[lookup], file=sys.stderr)
    sys.exit(1)
'''

FAKE_ORAS = r'''
import json
import os
import sys

args = sys.argv[1:]
with open(os.environ["TASK_TEST_LOG"], "a") as log:
    log.write(json.dumps({"tool": "oras", "args": args}) + "\n")

if args[:2] == ["manifest", "fetch"] and "--descriptor" in args:
    lookup = os.environ.get("TEST_CHART_LOOKUP", "missing")
    if lookup == "existing":
        print(json.dumps({"digest": os.environ["TEST_DIGEST"]}))
        sys.exit(0)
    errors = {
        "missing": f'Error response from registry: failed to find "{args[-1]}": {args[-1]}: not found',
        "denied": "Error response from registry: 403 Forbidden: denied",
        "timeout": "Error response from registry: context deadline exceeded",
    }
    print(errors[lookup], file=sys.stderr)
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
        self.output = self.root / "github-output"
        self.install_fake("docker", FAKE_DOCKER)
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
            IMAGE_REF=f"ghcr.io/example/gateway:pr-7-{COMMIT}",
            GITHUB_OUTPUT=str(self.output),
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

    def test_image_permission_error_does_not_allow_publication(self):
        result = self.run_task(IMAGE_PUBLISHED, TEST_IMAGE_LOOKUP="denied")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.output.exists())

    def test_image_lookup_reports_existing_digest_or_confirmed_absence(self):
        for lookup, expected in (
            ("existing", f"published=true\ndigest={DIGEST}\n"),
            ("missing", "published=false\n"),
        ):
            with self.subTest(lookup=lookup):
                self.output.unlink(missing_ok=True)
                result = self.run_task(IMAGE_PUBLISHED, TEST_IMAGE_LOOKUP=lookup)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(self.output.read_text(), expected)

    def test_chart_lookup_error_does_not_push(self):
        for lookup in ("denied", "timeout"):
            with self.subTest(lookup=lookup):
                self.log.write_text("")
                result = self.run_task(PUBLISH_CHARTS, TEST_CHART_LOOKUP=lookup)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertFalse(any(call["args"][0] == "push" for call in self.calls("helm")))

    def test_existing_chart_is_not_pushed(self):
        result = self.run_task(PUBLISH_CHARTS, TEST_CHART_LOOKUP="existing")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(any(call["args"][0] == "push" for call in self.calls("helm")))

    def test_publish_charts_defaults_to_the_commit_version_and_image_tag(self):
        result = self.run_task(PUBLISH_CHARTS)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"== stamp 0.0.0-sha-{COMMIT}", result.stdout)
        helm_calls = self.calls("helm")
        login = next(call["args"] for call in helm_calls if call["args"][:2] == ["registry", "login"])
        push = next(call["args"] for call in helm_calls if call["args"][0] == "push")
        lookup = self.calls("oras")[0]["args"]
        registry_config = login[login.index("--registry-config") + 1]
        self.assertEqual(lookup[lookup.index("--registry-config") + 1], registry_config)
        self.assertEqual(push[push.index("--registry-config") + 1], registry_config)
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

    def test_console_pins_the_workflow_sidecar_separately(self):
        console = self.chart.parent / "trogonai-console"
        console.mkdir()
        (console / "Chart.yaml").write_text("name: trogonai-console\n")
        (console / "values.yaml").write_text("serviceImage: {}\nworkflows: {image: {}}\n")
        (self.digests / "trogonai-console").write_text(DIGEST)
        sidecar = self.digests / "trogon-workflow-server"
        sidecar.write_text("invalid")
        for task in (PUBLISH_CHARTS, CHART_IMAGE_PINS):
            self.assertNotEqual(self.run_task(task).returncode, 0)
        self.assertFalse(self.calls("helm"))

        digest = "sha256:" + "f" * 64
        sidecar.write_text(digest)
        result = self.run_task(CHART_IMAGE_PINS)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"  workflows:\n    image:\n      tag: {COMMIT}\n      digest: {digest}\n", result.stdout)
        result = self.run_task(PUBLISH_CHARTS)
        self.assertEqual(result.returncode, 0, result.stderr)
        stamp, = [call for call in self.calls("yq") if ".workflows.image.digest" in call["args"][1]]
        self.assertIn(".workflows.image.tag = strenv(CHART_IMAGE_TAG)", stamp["args"][1])
        self.assertEqual(stamp["DIGEST"], digest)
        self.assertTrue(stamp["args"][-1].endswith("/trogonai-console/values.yaml"))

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
