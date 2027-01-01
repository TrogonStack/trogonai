import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TASKS = (
    Path(__file__).resolve().parents[2]
    / ".config/mise/tasks/github/workflows/release-artifacts"
)
RESOLVE_TASK = TASKS / "resolve-agent-release-version"
PACKAGE_TASK = TASKS / "package-agent-archive"
VERIFY_TASK = TASKS / "verify-agent-archive"
UPLOAD_TASK = TASKS / "agent-release-upload"
CRATE_VERSION = "1.2.3"
TAG = f"trogonai-agent@v{CRATE_VERSION}"
REPOSITORY = "example/project"
PLATFORMS = ("linux-x86_64", "linux-aarch64", "macos-x86_64", "macos-aarch64")
ASSETS = tuple(
    name
    for platform in PLATFORMS
    for name in (f"trogonai-{platform}.tar.gz", f"trogonai-{platform}.tar.gz.sha256")
)

FAKE_GH = r'''
import json
import os
import sys

args = sys.argv[1:]
with open(os.environ["GH_CALLS"], "a") as calls:
    calls.write(json.dumps(args) + "\n")

if args[:2] == ["release", "view"] or args[:2] == ["release", "upload"]:
    sys.exit(0)
if args[0] == "api":
    with open(os.environ["TEST_RELEASE"]) as release:
        print(release.read())
    sys.exit(0)
raise AssertionError(args)
'''


def github_download_url(tag, name):
    return f"https://github.com/{REPOSITORY}/releases/download/{tag.replace('@', '%40')}/{name}"


def published_release(tag=TAG, url=github_download_url):
    return {
        "tag_name": tag,
        "draft": False,
        "prerelease": False,
        "assets": [
            {"name": name, "state": "uploaded", "browser_download_url": url(tag, name)}
            for name in ASSETS
        ],
    }


class AgentReleaseTaskTestCase(unittest.TestCase):
    def setUp(self):
        self.temporary_directory = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary_directory.name)
        self.output = self.root / "github-output"
        self.output.touch()
        self.calls = self.root / "gh-calls.jsonl"
        self.commands = self.root / "bin"
        self.commands.mkdir()
        manifest = self.root / "rsworkspace/crates/harness/trogonai-harness-cli/Cargo.toml"
        manifest.parent.mkdir(parents=True)
        manifest.write_text(
            f'[package]\nname = "trogonai-harness-cli"\nversion = "{CRATE_VERSION}"\n'
        )

    def tearDown(self):
        self.temporary_directory.cleanup()

    def task_env(self, **overrides):
        env = dict(os.environ)
        env.update(
            PATH=str(self.commands) + os.pathsep + env["PATH"],
            GH_CALLS=str(self.calls),
            GH_TOKEN="non-secret-test-fixture",
            GITHUB_OUTPUT=str(self.output),
            GITHUB_REPOSITORY=REPOSITORY,
            GITHUB_WORKSPACE=str(self.root),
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


class ResolveAgentReleaseVersionTests(AgentReleaseTaskTestCase):
    def test_a_component_tag_naming_the_crate_version_resolves_to_that_version(self):
        result = self.run_task(RESOLVE_TASK, self.task_env(GITHUB_REF_NAME=TAG))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_text(), f"version={CRATE_VERSION}\n")

    def test_every_other_tag_is_refused(self):
        for tag in (
            f"v{CRATE_VERSION}",
            CRATE_VERSION,
            f"trogonai-agent@{CRATE_VERSION}",
            f"trogonai-agent@vv{CRATE_VERSION}",
            f"trogonai-agent@V{CRATE_VERSION}",
            f"acp-nats-stdio@v{CRATE_VERSION}",
            f"x-trogonai-agent@v{CRATE_VERSION}",
            f"trogonai-agent@v{CRATE_VERSION}-rc.1",
            "trogonai-agent@v1.2",
            "trogonai-agent@v",
        ):
            with self.subTest(tag=tag):
                self.output.write_text("")
                result = self.run_task(RESOLVE_TASK, self.task_env(GITHUB_REF_NAME=tag))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("trogonai-agent@v<major>.<minor>.<patch>", result.stderr)
                self.assertEqual(self.output.read_text(), "")

    def test_a_component_tag_naming_another_version_is_refused(self):
        result = self.run_task(RESOLVE_TASK, self.task_env(GITHUB_REF_NAME="trogonai-agent@v1.2.4"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"does not match trogonai-harness-cli version {CRATE_VERSION}", result.stderr)
        self.assertEqual(self.output.read_text(), "")


class VerifyAgentArchiveTests(AgentReleaseTaskTestCase):
    def setUp(self):
        super().setUp()
        self.directory = self.root / "dist"
        self.environment = self.task_env(
            VERSION=CRATE_VERSION, TARGET="x86_64-unknown-linux-gnu",
            PLATFORM="linux-x86_64", OUT_DIR=str(self.directory),
            GITHUB_ENV=str(self.root / "github-env"),
        )
        binary = self.root / "rsworkspace/target/x86_64-unknown-linux-gnu/release/trogonai-agent"
        binary.parent.mkdir(parents=True)
        binary.write_text(
            f'#!/bin/sh\nif [ "$1" = "--version" ]; then echo {CRATE_VERSION}; else read -r request; fi\n'
        )
        binary.chmod(0o755)
        result = self.run_task(PACKAGE_TASK, self.environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        binary.unlink()

    def assert_rejected(self, message):
        result = subprocess.run(
            [sys.executable, str(VERIFY_TASK)], env=self.environment, cwd=self.root,
            capture_output=True, text=True, timeout=45, check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(message, result.stderr)

    def test_a_binary_that_only_reports_its_version_cannot_pass(self):
        self.assert_rejected("agent exited before completing the turn")

    def test_the_unpacked_version_must_match_the_tag(self):
        self.environment["VERSION"] = "1.2.4"
        self.assert_rejected("unexpected packaged version")

    def test_the_checksum_must_match_the_exact_archive(self):
        with (self.directory / "trogonai-linux-x86_64.tar.gz").open("ab") as archive:
            archive.write(b"changed")
        self.assert_rejected("archive checksum mismatch")


class AgentReleaseUploadTests(AgentReleaseTaskTestCase):
    def setUp(self):
        super().setUp()
        artifacts = self.root / "artifacts"
        artifacts.mkdir()
        for name in ASSETS:
            (artifacts / name).write_text(name)
        gh = self.commands / "gh"
        gh.write_text(f"#!{sys.executable}\n{FAKE_GH}")
        gh.chmod(0o755)
        self.release = self.root / "release.json"

    def upload(self, release):
        self.release.write_text(json.dumps(release))
        return self.run_task(
            UPLOAD_TASK,
            self.task_env(GITHUB_REF_NAME=TAG, TEST_RELEASE=str(self.release)),
        )

    def recorded_calls(self):
        return [json.loads(line) for line in self.calls.read_text().splitlines()]

    def test_a_release_whose_assets_download_the_way_github_spells_them_is_accepted(self):
        result = self.upload(published_release())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"{TAG} carries every trogonai archive", result.stdout)
        self.assertIn(["api", f"repos/{REPOSITORY}/releases/tags/{TAG}"], self.recorded_calls())

    def test_assets_downloading_from_any_other_release_are_refused(self):
        for label, url in (
            ("a bare v tag", lambda tag, name: github_download_url(f"v{CRATE_VERSION}", name)),
            ("a bare version", lambda tag, name: github_download_url(CRATE_VERSION, name)),
            ("another repository", lambda tag, name: github_download_url(tag, name).replace(REPOSITORY, "other/project")),
        ):
            with self.subTest(label=label):
                result = self.upload(published_release(url=url))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("downloads from", result.stderr)

    def test_a_release_carrying_another_tag_is_refused(self):
        result = self.upload(published_release(tag=f"v{CRATE_VERSION}"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"tag_name is v{CRATE_VERSION}", result.stderr)


if __name__ == "__main__":
    unittest.main()
